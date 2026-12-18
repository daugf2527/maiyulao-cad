//! Pure, general-purpose, zero-domain-coupling Scene Intermediate Representation (IR)
//! and spatial/topological query primitives for CAD drawings.
//!
//! Provides:
//! - [`XClipIndex`]: O(N) SpatialFilter index with base-point & inverted-clip support.
//! - [`LayerTable`] & [`NormalizedLayerState`]: Case-insensitive layer visibility & `0`-layer inheritance.
//! - [`SceneMat2D`]: Exact 2D affine + OCS + mirror + MINSERT + XCLIP normalizer.
//! - [`DrawingUnits`]: `$INSUNITS` resolver (zero hardcoded `1e-6` assumptions).
//! - Font-aware text decoding (`decode_cad_text_for_font`), `<>` dimension substitution, missing SHX telemetry.
//! - [`NormalizedScene`] + `rstar::RTree` spatial indexes + 8-slot [`SCENE_CACHE`] LRU cache.
//! - 3 universal AI query primitives:
//!   - [`query_scene_entities_rs`]
//!   - [`list_block_instances_rs`]
//!   - [`extract_closed_loops_rs`]

use acadrust::entities::{
    AttachmentPoint, AttributeEntity, Dimension, Entity, EntityCommon,
    Insert, MText, Text,
    Viewport,
};
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::{CadDocument, EntityType, Handle};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::core::solver::{Precision, Solver, Strategy};
use i_overlay::float::clip::FloatClip;
use i_overlay::float::overlay::FloatOverlay;
use i_overlay::float::relate::FloatRelate;
use i_overlay::float::simplify::SimplifyShape;
use i_overlay::float::single::SingleFloatOverlay;
use i_overlay::string::clip::ClipRule;
use rayon::prelude::*;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use rustc_hash::FxHashMap;
use crate::components::UnionFind;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::f64::consts::{PI, TAU};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub const MAX_BLOCK_DEPTH: usize = crate::MAX_BLOCK_DEPTH;
pub const MAX_MINSERT_DIM: u16 = crate::MAX_MINSERT_GRID as u16;
const DEFAULT_SCENE_CACHE_MB: usize = 128;
const SCENE_TRIM_EVICT_THRESHOLD_BYTES: usize = 16 * 1024 * 1024;

use crate::transform::Mat4;
pub mod spatial;
mod xclip;
mod layer_table;
mod mat2d;
mod units_fonts;
mod wipeout;
mod query_engine;
mod planar_cycles;
mod arc_metric;
mod contour_identity;
pub(crate) mod shallow;
use arc_metric::ArcMetric;
pub use xclip::*;
pub use layer_table::*;
pub use mat2d::*;
pub use units_fonts::*;
pub use wipeout::*;
pub use query_engine::*;
pub(crate) use planar_cycles::*;
mod array_page;
mod array_bounds;
pub use array_page::{instance_mode, QueryPage};
use spatial::Representation;
pub mod source;

// ===========================================================================
// 6. NormalizedScene + SceneRTree + 8-Slot LRU Cache (SCENE_CACHE)
// ===========================================================================

/// The enclosing token supplies the document, layout and insertion path.
#[derive(Debug, Clone, Serialize)]
pub struct TextContributor {
    pub handle_hex: String,
    pub etype: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_id: Option<String>,
}

/// Additional measurement data stays out of ordinary point pages.
#[derive(Debug, Clone)]
struct HatchMetric {
    indices: Box<[usize]>,
    sampled: f64,
    method: &'static str,
    fallback: Option<&'static str>,
    xy: [f64; 6],
}

fn measure_hatch(
    h: &acadrust::entities::Hatch, plane: &Mat4,
) -> (Vec<[f64; 2]>, Box<HatchPaths>, Box<crate::entity_geom::hatch::HatchGeometry>, f64) {
    use kurbo::Shape;
    use std::cell::Cell;
    let mut indices = Vec::new();
    // Reserve finer angular resolution for small segments after chord subtraction.
    let full_steps = 2 * overlay_steps(1.);
    let refined_steps = |angle: f64, n: usize| {
        ((angle / TAU * full_steps as f64).ceil() as usize).max(n)
    };
    let extra = Cell::new(0usize);
    let rings = crate::project_hatch_loops(&h.paths, plane, usize::MAX, |angle, n| {
        extra.set(extra.get().saturating_add(refined_steps(angle, n) - n));
        n
    }, |i| indices.push(i));
    let sampled = compute_hatch_area_by_style(&rings, h.style);
    let hatch_geom = Box::new(crate::entity_geom::hatch::extract_hatch_geometry(
        h, plane, &rings, &indices,
    ));
    let (points, mut paths) = pack_hatch(rings, h.style);
    let xy = plane.to_affine2d();
    let [a, b, c, d, _, _] = xy;
    // Kurbo's Arc::area covers a full ellipse, irrespective of sweep.
    let whole = match h.paths.as_slice() {
        [path] if path.edges.len() == 1 && indices.len() == 1 =>
            crate::hatch_arc(&path.edges[0]).filter(|arc| arc.sweep_angle.abs() == TAU),
        _ => None,
    };
    let (area, method, fallback) = if let Some(arc) = whole {
        (arc.area() * (a * d - b * c).abs(), "kurbo_full_conic", None)
    } else if extra.get() == 0 {
        (sampled, "i_overlay_i64", None)
    } else if points.len().saturating_add(extra.get()) > MAX_OVERLAY_CONIC_POINTS {
        (sampled, "i_overlay_i64", Some("conic_point_budget"))
    } else {
        let mut refined_ids = Vec::with_capacity(indices.len());
        let refined = crate::project_hatch_loops(&h.paths, plane, usize::MAX,
            refined_steps, |i| refined_ids.push(i));
        if refined_ids != indices {
            (sampled, "i_overlay_i64", Some("ring_mapping_changed"))
        } else {
            let owned = refined.into_iter().filter(|r| r.len() >= 3)
                .map(std::borrow::Cow::Owned).collect();
            (overlay_components(owned, h.style).0, "i_overlay_i64_refined_conics", None)
        }
    };
    let (area, method, fallback) = if area.is_finite() && area >= 0. {
        (area, method, fallback)
    } else {
        (sampled, "i_overlay_i64", Some("invalid_refinement"))
    };
    paths.metric = Some(HatchMetric {
        indices: indices.into_boxed_slice(), sampled, method, fallback, xy,
    });
    (points, paths, hatch_geom, area)
}

/// Exclusive ends of projected rings in the shared point buffer.
#[derive(Debug, Clone, Serialize)]
pub struct HatchPaths {
    pub ends: Box<[usize]>,
    #[serde(serialize_with = "serialize_hatch_style")]
    pub style: acadrust::entities::HatchStyleType,
    #[serde(skip)]
    metric: Option<HatchMetric>,
}

/// Structured geometry for one `MULTILEADER` root (shared landing + 1..N leader lines).
#[derive(Debug, Clone, Serialize)]
pub struct MultiLeaderRootGeometry {
    pub leader_index: i32,
    pub connection_point: [f64; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landing_end: Option<[f64; 2]>,
    pub landing_distance: f64,
    /// Each leader line polyline in scene coordinates, ordered from arrowhead tip -> bends -> connection_point.
    pub lines: Vec<Vec<[f64; 2]>>,
}

/// Resolved arrowhead tip, unit direction (tip -> next vertex), and scene-scaled size.
#[derive(Debug, Clone, Serialize)]
pub struct MultiLeaderArrowhead {
    pub tip: [f64; 2],
    pub direction: [f64; 2],
    pub size: f64,
}

/// Structured geometry for `MULTILEADER` entities so query consumers can reconstruct
/// leader polylines, landings, arrowheads, and content attachment without `[0, 0]` pollution.
#[derive(Debug, Clone, Serialize)]
pub struct MultiLeaderGeometry {
    pub content_type: &'static str,
    /// Full leader polylines (`tip -> bends -> connection_point [-> landing_end]`).
    pub leaders: Vec<Vec<[f64; 2]>>,
    pub roots: Vec<MultiLeaderRootGeometry>,
    pub arrowheads: Vec<MultiLeaderArrowhead>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_at: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment_point: Option<&'static str>,
    pub text_height: f64,
    pub arrowhead_size: f64,
}

fn serialize_hatch_style<S: serde::Serializer>(
    style: &acadrust::entities::HatchStyleType,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use acadrust::entities::HatchStyleType::*;
    serializer.serialize_str(match style {
        Normal => "Normal",
        Outer => "Outer",
        Ignore => "Ignore",
    })
}

fn pack_hatch(
    rings: Vec<Vec<[f64; 2]>>,
    style: acadrust::entities::HatchStyleType,
) -> (Vec<[f64; 2]>, Box<HatchPaths>) {
    let mut count = 0;
    let ends: Box<[_]> = rings.iter().map(|ring| {
        count += ring.len();
        count
    }).collect();
    let mut iter = rings.into_iter();
    let mut points = iter.next().unwrap_or_default();
    points.reserve_exact(count - points.len());
    for ring in iter {
        points.extend(ring);
    }
    (points, Box::new(HatchPaths { ends, style, metric: None }))
}

#[derive(Debug, Clone, Default)]
pub struct SceneEntity {
    /// Which scene adapter produced the row when native geometry is unavailable.
    pub representation: Representation,
    /// Snapshot-local document identity. Host = 0, resolved XREFs = 1..N.
    pub source_document_id: usize,
    pub handle: u64,
    pub handle_hex: String,
    pub etype: String,
    pub layer: String,
    pub aci: u16,
    pub rgb: Option<[u8; 3]>,
    pub space: String,
    pub block_path: Arc<[String]>,
    /// Chain of INSERT instance handles from outermost to innermost (with `[row,col]` for MINSERT
    /// grids) so repeated insertions of the same block are uniquely identifiable.
    pub insert_handle_path: Arc<[String]>,
    /// Sub-entity discriminator when one CAD entity emits multiple logical items (e.g.
    /// `ACAD_TABLE_CELL` -> `"r{row}c{col}"`, `ACAD_PROXY_TEXT` -> `"t{idx}"`).
    pub sub_id: Option<String>,
    pub contributors: Option<Box<Vec<TextContributor>>>,
    pub bbox: [f64; 4],
    pub text: Option<String>,
    pub points: Vec<[f64; 2]>,
    pub hatch_paths: Option<Box<HatchPaths>>,
    pub hatch: Option<Box<crate::entity_geom::hatch::HatchGeometry>>,
    pub multileader: Option<Box<MultiLeaderGeometry>>,
    pub dimension: Option<Box<crate::entity_geom::dimension::DimensionGeometry>>,
    pub length: f64,
    pub area: f64,
    pub closed: bool,
    pub height: f64,
    pub rotation_deg: f64,
    /// True when this entity lies strictly behind a higher-draw-order `WIPEOUT` mask (`V6-16`).
    pub occluded_by_wipeout: bool,
    /// True when this entity originates from a non-plottable layer in its owning document / host
    /// `XREF|LAYER` override (preserving nonplot exclusions across attached XREFs).
    pub(crate) nonplot_in_source: bool,
    /// Optional per-segment `(signed_delta_area, exact_arc_length)` metadata for open curved entities
    /// (`ARC`, open bulge `LWPOLYLINE`) so stitched planar cycles preserve exact Green's Theorem
    /// area and analytic arc perimeter (`V6-09b`).
    pub seg_curvatures: Vec<(f64, f64)>,
    /// Source geometry in scene coordinates. Kept only for conics, not serialized.
    pub projected_arc: Option<Box<crate::transform::ProjectedArc>>,
    /// One map per contiguous spline part, indexed by the original sampled chord.
    pub spline_map: Option<Box<crate::curves::SplineMap>>,
    /// Exact line/arc segments for closed bulge polylines so Boolean unions refine bulge arcs
    /// to the same `AREA_REL_ERROR` bound as native `CIRCLE`/`ELLIPSE`. Not serialized.
    pub curve_segments: Option<Box<Vec<PolyCurveSeg>>>,
    /// Full model-space placement shared by all parts of this source instance.
    pub spatial: Option<spatial::SpatialSource>,
}

impl SceneEntity {
    fn hatch_rings(&self) -> impl Iterator<Item = &[[f64; 2]]> {
        self.hatch_paths.iter().flat_map(|p| p.ends.iter()).scan(0, |start, &end| {
            let ring = self.points.get(*start..end)?;
            *start = end;
            Some(ring)
        })
    }

    fn filled_rings(&self, paths: &HatchPaths) -> Vec<Vec<[f64; 2]>> {
        hatch_fill_paths(self.hatch_rings().filter(|r| r.len() >= 3)
            .map(std::borrow::Cow::Borrowed).collect(), paths.style)
    }

    // A clamped spline can return to its start without a DXF closure flag.
    // Keep the reader flag and length unchanged. Only area consumers use this view.
    fn closed_for_area(&self) -> bool {
        if self.closed {
            return true;
        }
        if self.etype != "SPLINE" || self.sub_id.is_some() || self.points.len() < 4
            || self.points.first() != self.points.last()
        {
            return false;
        }
        let Some(map) = self.spline_map.as_deref() else { return false };
        let Some(spatial::Geometry::Spline { data }) =
            self.spatial.as_ref().map(|s| s.geometry.as_ref()) else { return false };
        let Some([part]) = data.placed_parts.as_deref() else { return false };
        let def = &data.definition;
        let Ok(d) = usize::try_from(def.degree) else { return false };
        let n = def.controls.len();
        // trace_knots has already validated monotonicity, multiplicities and weights.
        if map.basis != crate::curves::SplineBasis::Knots || map.part_index != 0
            || def.closed || def.periodic || d == 0 || d >= n || def.knots.len() != n + d + 1
            || def.knots[0] != def.knots[d] || def.knots[n] != def.knots[n + d]
            || def.controls[0] != def.controls[n - 1] || part.is_empty()
            || part[0][..3] != part[part.len() - 1][..3]
            || !part.iter().all(|p| p[2] == part[0][2])
        {
            return false;
        }
        use geo::{algorithm::sweep::Intersections, line_intersection::LineIntersection};
        let lines = self.points.windows(2).map(|w| geo::Line::new(w[0], w[1]));
        if lines.clone().any(|l| l.start == l.end) {
            return false;
        }
        // A simple closed chain has one endpoint intersection per chord.
        // A crossing, retraced segment or extra contact stays in the open network.
        let mut contacts = 0;
        for (a, b, hit) in Intersections::from_iter(lines) {
            if !matches!(hit, LineIntersection::SinglePoint { is_proper: false, .. })
                || (a.end != b.start && b.end != a.start)
            {
                return false;
            }
            contacts += 1;
        }
        contacts == self.points.len() - 1
    }
}

/// Page entries borrow their original scene row, including paths and native curves.
#[derive(Debug, Clone, Copy)]
pub struct QueryEntity<'a> {
    pub entity: &'a SceneEntity,
    include_points: bool,
    viewport_ref: Option<(usize, u128)>,
}

impl Serialize for SceneEntity {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        QueryEntity { entity: self, include_points: true, viewport_ref: None }.serialize(serializer)
    }
}

impl Serialize for QueryEntity<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename = "SceneEntity")]
        struct Fields<'a> {
            source_document_id: usize,
            handle: u64,
            handle_hex: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            source_ref: Option<String>,
            etype: &'a str,
            layer: &'a str,
            aci: u16,
            #[serde(skip_serializing_if = "Option::is_none")]
            rgb: Option<[u8; 3]>,
            space: &'a str,
            block_path: &'a [String],
            #[serde(default, skip_serializing_if = "<[String]>::is_empty")]
            insert_handle_path: &'a [String],
            #[serde(default, skip_serializing_if = "Option::is_none")]
            sub_id: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            contributors: Option<&'a [TextContributor]>,
            bbox: [f64; 4],
            text: Option<&'a str>,
            points: &'a [[f64; 2]],
            #[serde(skip_serializing_if = "Option::is_none")]
            hatch_paths: Option<&'a HatchPaths>,
            #[serde(skip_serializing_if = "Option::is_none")]
            hatch: Option<&'a crate::entity_geom::hatch::HatchGeometry>,
            #[serde(skip_serializing_if = "Option::is_none")]
            multileader: Option<&'a MultiLeaderGeometry>,
            #[serde(skip_serializing_if = "Option::is_none")]
            dimension: Option<&'a crate::entity_geom::dimension::DimensionGeometry>,
            #[serde(flatten, skip_serializing_if = "Option::is_none")]
            polyline_width: Option<spatial::PolylineWidthSummary>,
            length: f64,
            area: f64,
            closed: bool,
            #[serde(default)]
            height: f64,
            rotation_deg: f64,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            occluded_by_wipeout: bool,
        }
        let Self { entity: e, include_points, viewport_ref } = *self;
        Fields {
            source_document_id: e.source_document_id,
            handle: e.handle,
            handle_hex: &e.handle_hex,
            source_ref: viewport_ref.map(|(row, hash)| source::viewport_key(e.handle, row, hash)),
            etype: &e.etype,
            layer: &e.layer,
            aci: if e.aci == 0 { 7 } else { e.aci },
            rgb: e.rgb,
            space: &e.space,
            block_path: &e.block_path,
            insert_handle_path: &e.insert_handle_path,
            sub_id: e.sub_id.as_deref(),
            contributors: e.contributors.as_ref().map(|v| v.as_slice()),
            bbox: e.bbox,
            text: e.text.as_deref(),
            points: if include_points { &e.points } else { &[] },
            hatch_paths: if include_points { e.hatch_paths.as_deref() } else { None },
            hatch: if include_points { e.hatch.as_deref() } else { None },
            multileader: if include_points { e.multileader.as_deref() } else { None },
            dimension: if include_points { e.dimension.as_deref() } else { None },
            polyline_width: e.spatial.as_ref().and_then(spatial::SpatialSource::polyline_width_summary),
            length: e.length,
            area: e.area,
            closed: e.closed,
            height: e.height,
            rotation_deg: e.rotation_deg,
            occluded_by_wipeout: e.occluded_by_wipeout,
        }.serialize(serializer)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockInstanceRow {
    /// Document owning the INSERT, and the external target if resolved.
    pub source_document_id: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub referenced_document_id: Option<usize>,
    /// Complete placement path, including this INSERT and its array cell.
    pub insert_handle_path: Arc<[String]>,
    #[serde(flatten)]
    definition: Arc<InsertFields>,
    pub x: f64,
    pub y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation_deg: f64,
    pub minsert_row: u16,
    pub minsert_col: u16,
    pub bbox: [f64; 4],
    pub attribs: Arc<BTreeMap<String, String>>,
}

/// Immutable within one expansion, including its inherited layer and space.
/// Never key this by block name: the same definition can have many owners.
#[derive(Debug, Serialize)]
pub struct InsertFields {
    pub handle: u64,
    pub handle_hex: String,
    pub block_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_block: Option<String>,
    #[serde(default)]
    pub raw_block_name: String,
    #[serde(default)]
    pub is_dynamic_block: bool,
    pub layer: String,
    pub space: String,
}

impl std::ops::Deref for BlockInstanceRow {
    type Target = InsertFields;
    fn deref(&self) -> &Self::Target {
        &self.definition
    }
}

/// Directed fractions within a source sample. A refined spline edge is sampled
/// in parameter space, so interpolating the original XY chord can miss its ends.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct EdgeSource {
    pub chord: [usize; 2],
    pub interval: [f64; 2],
}

impl EdgeSource {
    fn whole(row: usize, chord: usize) -> Self {
        Self { chord: [row, chord], interval: [0., 1.] }
    }

    fn portion(self, t0: f64, t1: f64) -> Self {
        let [a, b] = self.interval;
        let at = |t| if t == 1.0 { b } else { a + (b - a) * t };
        Self { interval: [at(t0), at(t1)], ..self }
    }

    fn oriented(mut self, reverse: bool) -> Self {
        if reverse {
            self.interval.swap(0, 1);
        }
        self
    }

    /// Parameters on this contributor's original projected arc. A lifted
    /// endpoint is not proof of an intersection on the underlying conic.
    pub fn arc_parameters(&self, chord: &crate::transform::ProjectedArc) -> Option<[f64; 2]> {
        let at = |t| chord_angle_offset(chord.sweep, t).map(|q| chord.start + q);
        Some([at(self.interval[0])?, at(self.interval[1])?])
    }

    pub fn spline_parameters(&self, scene: &NormalizedScene) -> Option<crate::curves::SplineInterval> {
        let [row, ordinal] = self.chord;
        let entity = scene.entities.get(row)?;
        let map = entity.spline_map.as_deref()?;
        if map.ends.len() + 1 != entity.points.len() { return None; }
        map.interval(ordinal, self.interval)
    }
}

/// Scene-local indices, valid only with the same NormalizedScene snapshot.
/// A stitched edge may have several contributors after coincident-edge merging.
#[derive(Debug, Clone, Default, Serialize)]
pub struct LoopOrigins {
    #[serde(skip)]
    spline_partition: Option<usize>,
    #[serde(skip)]
    support: Option<Box<crate::transform::ProjectedArc>>,
    #[serde(skip)]
    basis: loop_measure::Basis,
    #[cfg(test)]
    #[serde(skip)]
    area_inputs: Vec<(usize, usize)>,
    pub contours: Vec<usize>,
    /// (edge starting vertex, source oriented along the face walk).
    pub edges: Vec<(usize, EdgeSource)>,
    /// Contributors of deduplicated contours, without claiming vertex alignment.
    pub duplicates: Vec<usize>,
    #[serde(skip)]
    cluster: Option<Box<ClusterEvidence>>,
    #[serde(skip)]
    touching_hole: Option<Box<TouchingHole>>,
}

/// A dual-graph decision before nesting and boolean overlay, not a final deduction.
#[derive(Debug, Clone)]
struct TouchingHole {
    depth: usize,
    sample: Option<EdgeSource>,
    from_duplicate: bool,
}

/// Count face edges once even when several coincident contributors moved.
/// Keep just one affected source chord, never an arbitrary coincident source.
#[derive(Debug, Clone, Default)]
struct ClusterEvidence {
    movement: loop_measure::ChordMovement,
    moved_edges: usize,
    duplicate_moved_edges: usize,
    sample: Option<[usize; 2]>,
}

impl LoopOrigins {
    fn merge_duplicate_evidence(&mut self, other: &mut Self) {
        if self.touching_hole.is_none() {
            self.touching_hole = other.touching_hole.take();
            if let Some(hole) = &mut self.touching_hole {
                hole.from_duplicate = true;
            }
        }
        if let Some(extra) = &other.cluster {
            let kept = self.cluster.get_or_insert_with(Default::default);
            kept.duplicate_moved_edges += extra.moved_edges + extra.duplicate_moved_edges;
            kept.sample = kept.sample.or(extra.sample);
        }
    }

    fn source_ref(scene: &NormalizedScene, row: usize) -> Option<String> {
        let e = scene.entities.get(row).filter(|e| e.handle != 0)?;
        if let Some((index, hash)) = source::viewport_ref(scene, row) {
            return Some(source::viewport_key(e.handle, index, hash));
        }
        scene.snapshot_version.as_deref()
            .filter(|_| !scene.space_scales.contains_key(&e.space))
            .map(|version| source::key(version, scene, e))
    }

    fn chord_sample(scene: &NormalizedScene, [row, chord]: [usize; 2]) -> Option<serde_json::Value> {
        let e = scene.entities.get(row).filter(|e| e.handle != 0)?;
        let mut sample = source::identity(e);
        sample["chord"] = chord.into();
        if let Some(key) = Self::source_ref(scene, row) {
            sample["source_ref"] = key.into();
        }
        Some(sample)
    }

    fn hole_detail(&self, scene: &NormalizedScene) -> Option<Box<serde_json::Value>> {
        let hole = self.touching_hole.as_ref()?;
        let sample = hole.sample.and_then(|edge| {
            let mut sample = Self::chord_sample(scene, edge.chord)?;
            sample["chord_interval"] = serde_json::json!(edge.interval);
            if let Some(range) = edge.spline_parameters(scene) {
                sample["spline_interval"] = serde_json::json!(range);
            }
            Some(sample)
        });
        Some(Box::new(serde_json::json!({
            "dual_depth": hole.depth, "from_duplicate": hole.from_duplicate, "sample": sample,
        })))
    }

    fn cluster_detail(&self, scene: &NormalizedScene) -> Option<Box<serde_json::Value>> {
        let evidence = self.cluster.as_ref()?;
        let sample = evidence.sample.and_then(|chord| Self::chord_sample(scene, chord));
        Some(Box::new(serde_json::json!({
            "moved_edges": evidence.moved_edges,
            "duplicate_moved_edges": evidence.duplicate_moved_edges,
            "sample": sample,
        })))
    }
}

pub(crate) fn loop_evidence_counts(rows: &[ClosedLoopRow]) -> (usize, usize) {
    rows.iter().fold((0, 0), |(clustered, holes), row| {
        (clustered + usize::from(row.origins.cluster.is_some()),
         holes + usize::from(row.origins.touching_hole.is_some()))
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct ClosedLoopRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measurement: Option<Box<loop_measure::LoopMeasurement>>,
    #[serde(skip)]
    pub origins: Arc<LoopOrigins>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_cluster: Option<Box<serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touching_hole_candidate: Option<Box<serde_json::Value>>,
    pub id: usize,
    pub layer: String,
    pub layer_kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_layers: Vec<String>,
    pub area: f64,
    pub area_m2: Option<f64>,
    pub perimeter: f64,
    pub bbox: [f64; 4],
    pub centroid: [f64; 2],
    pub vertices: Vec<[f64; 2]>,
    pub contained_texts: Vec<String>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryResult<Row = SceneEntity> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_version: Option<String>,
    pub ok: bool,
    pub active_layout: String,
    pub units: DrawingUnits,
    pub missing_shx_fonts: Vec<String>,
    pub total: usize,
    pub offset: usize,
    pub returned: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
    #[serde(default)]
    pub depth_truncated_count: usize,
    #[serde(default)]
    pub cycle_refs_count: usize,
    #[serde(default)]
    pub invalid_entities_skipped: usize,
    #[serde(default)]
    pub occluded_entities_count: usize,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
    pub entities: Vec<Row>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockInstancesResult<Row = BlockInstanceRow> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_version: Option<String>,
    pub ok: bool,
    pub active_layout: String,
    pub units: DrawingUnits,
    pub total: usize,
    pub offset: usize,
    pub returned: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
    pub instances: Vec<Row>,
}

/// Native PaperSpace geometry metrics (sheet border, title block, paper annotations — NEVER mixed with viewports).
#[derive(Debug, Clone, Serialize)]
pub struct PaperNativeMeasure {
    #[serde(skip)]
    pub(crate) net_before_rounding: Option<f64>,
    pub units: String,
    pub units_source: String,
    pub total_gross_area: Option<f64>,
    pub total_net_area: Option<f64>,
    pub total_linear_length: f64,
    pub hatch_area: f64,
    #[serde(default)]
    pub area_certainty: AreaCertainty,
}

/// Real-world ModelSpace area visible through one viewport or the union of all viewports (always in Model units).
#[derive(Debug, Clone, Serialize)]
pub struct ViewportModelArea {
    pub units: String,
    pub units_source: String,
    pub total_gross_area: Option<f64>,
    pub total_net_area: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2_unavailable_reason: Option<String>,
    pub scale_source: String,
    #[serde(default)]
    pub area_certainty: AreaCertainty,
}

/// Per-viewport measurement breakdown (`v5 §2.4`).
#[derive(Debug, Clone, Serialize)]
pub struct ViewportMeasureEntry {
    pub handle: String,
    pub id: i16,
    pub scale_ratio: String,
    pub lambda: f64,
    pub twist_deg: f64,
    pub clip_model_polygon: Vec<[f64; 2]>,
    pub model: ViewportModelArea,
    pub paper_projected_gross_area: Option<f64>,
    pub paper_projected_net_area: Option<f64>,
    pub frozen_layers_in_vp: Vec<String>,
    pub degraded_reasons: Vec<String>,
}

/// Complete three-part PaperSpace measurement breakdown (`paper`, `viewports`, `model_visible_union`).
#[derive(Debug, Clone, Serialize)]
pub struct PaperSpaceMeasureBreakdown {
    pub paper: PaperNativeMeasure,
    pub viewports: Vec<ViewportMeasureEntry>,
    pub model_visible_union: ViewportModelArea,
    #[serde(skip_serializing)]
    pub paper_rows: Vec<ClosedLoopRow>,
    #[serde(skip_serializing)]
    pub(crate) paper_layer_lengths: HashMap<String, f64>,
    #[serde(skip)]
    pub(crate) paper_clip_handles: HashSet<u64>,
    #[serde(skip_serializing)]
    pub paper_loops_incomplete: bool,
    #[serde(skip_serializing)]
    pub paper_degraded: bool,
    #[serde(skip_serializing)]
    pub paper_degraded_reasons: Vec<String>,
    #[serde(skip_serializing)]
    pub paper_excluded_nonplot_layers: Vec<ExcludedNonplotLayer>,
    #[serde(skip_serializing)]
    pub combined_area_certainty: AreaCertainty,
}

/// Unified kernel certainty state for closed-loop area quantities consumed identically by
/// JSON (`measure`, `loops`, `audit`, per-layer summaries); `layers.csv` remains 4-column
/// backward compatible and clears `closed_area` when degraded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AreaCertainty {
    #[default]
    Exact,
    Approximate,
    Partial,
    LowerBound,
    Unavailable,
}

impl AreaCertainty {
    /// Monotone lattice meet: the weakest certainty state always dominates
    /// (`Unavailable` > `Partial` > `LowerBound` > `Approximate` > `Exact`).
    /// All output surfaces MUST combine kernel certainties through this single rule
    /// rather than re-deriving certainty independently.
    #[inline]
    pub const fn combine(self, other: Self) -> Self {
        use AreaCertainty::*;
        match (self, other) {
            (Unavailable, _) | (_, Unavailable) => Unavailable,
            (Partial, _) | (_, Partial) => Partial,
            (LowerBound, _) | (_, LowerBound) => LowerBound,
            (Approximate, _) | (_, Approximate) => Approximate,
            (Exact, Exact) => Exact,
        }
    }

    #[inline]
    pub const fn is_reliable(self) -> bool {
        matches!(self, AreaCertainty::Exact | AreaCertainty::Approximate)
    }
}

/// Values use the top-level net area's squared drawing units, after any scale.
/// Local sampling bounds exclude changes in topology and cannot bound the total.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct NetAreaError {
    before_output_rounding: Option<f64>,
    absolute_output_rounding: Option<f64>,
    bound_unavailable_reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    same_depth_union: Option<OverlayError>,
}

impl NetAreaError {
    pub(crate) fn new(raw: Option<f64>, reported: Option<f64>, certainty: AreaCertainty) -> Self {
        let pair = raw.zip(reported).filter(|(a, b)| a.is_finite() && b.is_finite());
        let reason = match (pair, certainty) {
            (None, _) => "net_area_unavailable",
            (_, AreaCertainty::Exact) => "placement_and_arithmetic_error_not_verified",
            (_, AreaCertainty::Approximate) => "approximation_and_topology_error_not_verified",
            _ => "incomplete_geometry",
        };
        Self {
            before_output_rounding: pair.map(|(a, _)| a),
            absolute_output_rounding: pair.map(|(a, b)| (a - b).abs()),
            bound_unavailable_reason: reason,
            same_depth_union: None,
        }
    }

    pub(crate) fn with_union(mut self, stats: OverlayError, scale: f64) -> Self {
        if self.before_output_rounding.is_some() && stats.union_calls > 0 {
            let mut scaled = OverlayError::default();
            scaled.merge(stats, scale);
            self.same_depth_union = Some(scaled);
        }
        self
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ClosedLoopsResult {
    pub ok: bool,
    pub active_layout: String,
    #[serde(default)]
    pub layout_selection_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_layout_per_tilemode: Option<String>,
    pub units: DrawingUnits,
    #[serde(default)]
    pub units_source: String,
    pub total: usize,
    pub returned: usize,
    /// Strictly pagination truncation (`returned < total`), never conflated with loop noding truncation.
    pub truncated: bool,
    /// True when loop computation itself was incomplete (e.g. noding budget exceeded or scene truncated).
    #[serde(default)]
    pub loops_incomplete: bool,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub degraded_reasons: Vec<String>,
    #[serde(default)]
    pub area_certainty: AreaCertainty,
    pub net_area_error: NetAreaError,
    pub total_net_area: Option<f64>,
    pub total_gross_area: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_lower_bound: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_gross_area_lower_bound: Option<f64>,
    #[serde(default)]
    pub hatch_area: f64,
    #[allow(dead_code)]
    pub total_net_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_insunits_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub area_m2_confidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meters_per_scaled_unit: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scale_zones: Vec<crate::ScaleZoneRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_m2_declared: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_scale: Option<crate::CalibratedScale>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measure_scale: Option<f64>,
    #[serde(default)]
    pub scale_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2_unavailable_reason: Option<String>,
    pub loops: Vec<ClosedLoopRow>,
    pub clustered_loop_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touching_hole_candidate_count: Option<std::num::NonZeroUsize>,
    #[serde(default)]
    pub excluded_nonplot_layers: Vec<ExcludedNonplotLayer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_mismatch_warning: Option<crate::UnitMismatchWarning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper: Option<PaperNativeMeasure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewports: Option<Vec<ViewportMeasureEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_visible_union: Option<ViewportModelArea>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_tol_applied: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_snapped_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partial_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_work_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_work_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_elapsed_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct CachedAllLoops {
    pub(crate) overlay_error: OverlayError,
    pub(crate) clip_area: Option<Result<source::ClipArea, &'static str>>,
    #[cfg(test)]
    traces: Vec<area_trace::Space>,
    pub rows: Vec<ClosedLoopRow>,
    pub total_net_area: Option<f64>,
    pub total_gross_area: Option<f64>,
    pub total_net_area_lower_bound: Option<f64>,
    pub total_gross_area_lower_bound: Option<f64>,
    pub area_certainty: AreaCertainty,
    pub hatch_area: f64,
    #[allow(dead_code)]
    pub total_net_area_m2: Option<f64>,
    pub overlay_shapes_count: usize,
    pub open_segments_processed: usize,
    pub stitched_open_cycles: usize,
    pub by_layer_net_area: HashMap<String, f64>,
    pub by_layer_certainty: HashMap<String, AreaCertainty>,
    pub loops_incomplete: bool,
    pub degraded: bool,
    pub degraded_reasons: Vec<String>,
    pub partial_reasons: Vec<String>,
    pub loop_work_used: Option<u64>,
    pub loop_work_limit: Option<u64>,
    pub loop_elapsed_ms: Option<u64>,
    pub excluded_nonplot_layers: Vec<ExcludedNonplotLayer>,
    pub gap_tol_applied: Option<f64>,
    pub gap_snapped_count: usize,
}

impl CachedAllLoops {
    fn retained_bytes(&self) -> usize {
        let loops = self;
        storage(&loops.rows)
            + strings(&loops.degraded_reasons)
            + storage(&loops.excluded_nonplot_layers)
            + loops
                .rows
                .iter()
                .map(|r| {
                    storage(&r.vertices)
                        + std::mem::size_of::<LoopOrigins>() + 2 * std::mem::size_of::<usize>()
                        + storage(&r.origins.edges)
                        + storage(&r.origins.contours)
                        + storage(&r.origins.duplicates)
                        + r.origins.support.as_deref().map_or(0, std::mem::size_of_val)
                        + r.origins.cluster.as_ref().map_or(0, |_| std::mem::size_of::<ClusterEvidence>())
                        + r.origins.touching_hole.as_ref().map_or(0, |_| std::mem::size_of::<TouchingHole>())
                        + strings(&r.contained_texts)
                        + strings(&r.source_layers)
                        + r.layer_kind.capacity()
                        + r.layer.capacity()
                        + r.source.capacity()
                })
                .sum::<usize>()
            + loops.by_layer_net_area.capacity() * 64
            + loops.by_layer_certainty.capacity() * 64
            + loops.by_layer_net_area.keys().chain(loops.by_layer_certainty.keys())
                .map(String::capacity).sum::<usize>()
            + loops.excluded_nonplot_layers.iter().map(|r| r.layer.capacity()).sum::<usize>()
    }

    fn unavailable(reason: String) -> Self {
        Self {
            #[cfg(test)]
            traces: vec![],
            overlay_error: OverlayError::default(),
            rows: Vec::new(),
            clip_area: None,
            total_net_area_m2: None,
            overlay_shapes_count: 0,
            open_segments_processed: 0,
            stitched_open_cycles: 0,
            by_layer_net_area: HashMap::new(),
            by_layer_certainty: HashMap::new(),
            total_net_area: None,
            total_gross_area: None,
            total_net_area_lower_bound: None,
            total_gross_area_lower_bound: Some(0.0),
            area_certainty: AreaCertainty::Unavailable,
            hatch_area: 0.0,
            loops_incomplete: true,
            degraded: true,
            degraded_reasons: vec![reason],
            partial_reasons: Vec::new(),
            loop_work_used: None,
            loop_work_limit: None,
            loop_elapsed_ms: None,
            excluded_nonplot_layers: Vec::new(),
            gap_tol_applied: None,
            gap_snapped_count: 0,
        }
    }
}

struct LeasedAllLoops {
    loops: CachedAllLoops,
    _lease: crate::memory_budget::Lease,
}

struct LeasedCanonical {
    view: cad_kernel::CanonicalScene,
    _lease: crate::memory_budget::Lease,
}

// Ranges cover the projected rows only, excluding the paper frame.
struct ViewportRows {
    rows: std::ops::Range<usize>,
    handle: u64,
    scale: f64,
}

#[derive(serde::Serialize)]
struct XrefIssue {
    source_document_id: usize,
    block_name: String,
    reason: &'static str,
    // Count INSERT visits like missing_xrefs_count, not MINSERT cells.
    count: usize,
    first_insert_handle_path: Vec<String>,
}

pub struct NormalizedScene {
    pub path: String,
    // Bound to the loaded drawing and its tracked XREFs before publishing the scene.
    snapshot_version: Option<Box<str>>,
    doc_reasons: Vec<String>,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub units: DrawingUnits,
    pub layers: LayerTable,
    pub missing_shx_fonts: Vec<String>,
    pub entities: Vec<SceneEntity>,
    pub block_instances: Vec<BlockInstanceRow>,
    // Only placed model clips. Descendants reuse their ancestors via INSERT path prefixes.
    model_clips: BTreeMap<Arc<[String]>, ActiveClip>,
    pub entity_rtree: cad_kernel::canonical_scene::EntityIndex,
    pub block_rtree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    pub text_rtree: RTree<GeomWithData<[f64; 2], usize>>,
    /// Linear scale factor `paper_units / model_units` for each `space` (default `1.0`).
    /// For a 1:100 PaperSpace viewport, `space_scales["Layout1:VP2"] = 0.01`, so real-world
    /// length is `paper_len / scale` and real-world area is `paper_area / (scale * scale)`.
    pub space_scales: HashMap<String, f64>,
    viewport_rows: Vec<ViewportRows>,
    pub truncated: bool,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub invalid_entities_skipped: usize,
    pub missing_xrefs_count: usize,
    pub missing_xref_blocks: Vec<String>,
    xref_issues: Vec<XrefIssue>,
    pub occluded_entities_count: usize,
    pub calibrated_scale: Option<crate::CalibratedScale>,
    spline_errors: Vec<String>,
    // Wire projections contribute length but never enter the planar loop solver.
    projection_errors: Vec<String>,
    /// World-space dimension protocol samples for dimensional-homogeneity `m_per_cad` resolution.
    pub dim_samples: Vec<crate::DimScaleSample>,
    query_enrich: Option<Arc<crate::v7_bridge::CachedQueryEnrich>>,
    cached_all_loops: OnceLock<LeasedAllLoops>,
    cached_layer_loops: OnceLock<LeasedAllLoops>,
    cached_canonical: OnceLock<LeasedCanonical>,
    unavailable_canonical: OnceLock<Box<cad_kernel::CanonicalScene>>,
    loops_init_lock: Mutex<()>,
    canonical_init_lock: Mutex<()>,
    _mem_lease: crate::memory_budget::Lease,
}

impl NormalizedScene {
    pub(crate) fn quantity_degradations(&self) -> Vec<String> {
        let mut reasons = collect_scene_input_degradations(self);
        reasons.extend_from_slice(&self.projection_errors);
        self.append_doc_reasons(&mut reasons);
        reasons
    }

    pub(crate) fn append_doc_reasons(&self, reasons: &mut Vec<String>) {
        for reason in &self.doc_reasons {
            if !reasons.contains(reason) {
                reasons.push(reason.clone());
            }
        }
    }

    pub(crate) fn query_enrich(&self) -> Option<&Arc<crate::v7_bridge::CachedQueryEnrich>> {
        self.query_enrich.as_ref()
    }

    /// Project this [`NormalizedScene`] into the domain-agnostic [`cad_kernel::CanonicalScene`]
    /// contract (compact `style_id`/`clip_id`/`flags` + bulk-loaded R*-Tree + unified diagnostics).
    pub fn to_canonical_scene(&self) -> cad_kernel::CanonicalScene {
        let mut style_idx: HashMap<String, u32> = HashMap::new();
        let mut exact_layers: HashMap<&str, u32> = HashMap::new();
        let mut styles: Vec<cad_kernel::CanonicalVisualStyle> = Vec::new();
        let mut entities: Vec<cad_kernel::CanonicalEntity> =
            Vec::with_capacity(self.entities.len());
        for ent in &self.entities {
            let style_id = *exact_layers.entry(&ent.layer).or_insert_with(|| {
                let key = ent.layer.to_ascii_lowercase();
                let layer = self.layers.states.get(&key);
                *style_idx.entry(key).or_insert_with(|| {
                    let id = styles.len() as u32;
                    styles.push(cad_kernel::CanonicalVisualStyle {
                        layer_name: ent.layer.clone(),
                        aci: Some(layer.map(|ls| ls.aci).unwrap_or(7).clamp(0, 255) as u8),
                        rgb: layer.and_then(|ls| ls.true_color)
                            .map(|(r, g, b)| [r, g, b]).unwrap_or([255, 255, 255]),
                        lineweight_mm: None,
                        linetype_name: "Continuous".to_string(),
                        world_lt_scale: 1.0,
                    });
                    id
                })
            });
            let mut flags: u16 = 0;
            if !self.layers.is_entity_plottable(ent) {
                flags |= cad_kernel::canonical_scene::FLAG_NONPLOT;
            }
            if ent.closed {
                flags |= cad_kernel::canonical_scene::FLAG_CLOSED;
            }
            if ent.occluded_by_wipeout {
                flags |= cad_kernel::canonical_scene::FLAG_OCCLUDED;
            }
            if ent.text.is_some() {
                flags |= cad_kernel::canonical_scene::FLAG_IS_TEXT;
            }
            entities.push(cad_kernel::CanonicalEntity {
                handle: ent.handle,
                etype: ent.etype.clone(),
                layer: ent.layer.clone(),
                bbox: ent.bbox,
                length: ent.length,
                area: ent.area,
                text: ent.text.clone(),
                block_path: ent.block_path.clone(),
                insert_handle_path: ent.insert_handle_path.clone(),
                style_id,
                clip_id: 0,
                flags,
            });
        }
        cad_kernel::CanonicalScene::from_indexed_entities(
            self.path.clone(),
            self.active_layout.clone(),
            self.ucs_deg,
            styles,
            Vec::new(),
            entities,
            cad_kernel::CanonicalDiagnostics {
                depth_truncated_count: self.depth_truncated_count,
                cycle_refs_count: self.cycle_refs_count,
                invalid_entities_skipped: self.invalid_entities_skipped,
                occluded_entities_count: self.occluded_entities_count,
                bbox_outliers_excluded: 0,
                degraded_reasons: self.spline_errors.iter().chain(&self.projection_errors).cloned().collect(),
            },
            Some(&self.entity_rtree),
        )
    }

    fn estimate_canonical_pre_bytes(&self) -> usize {
        self.entities
            .len()
            .saturating_mul(std::mem::size_of::<cad_kernel::CanonicalEntity>() + 128)
            .saturating_add(self.layers.states.len().saturating_mul(96))
    }

    fn estimate_loops_pre_bytes(&self) -> usize {
        estimate_loop_workspace(self.entities.iter(), false)
    }

    /// Fallibly materialize [`cad_kernel::CanonicalScene`], reserving working-set budget BEFORE allocation
    /// and coalescing concurrent initializations on the same scene via a per-scene single-flight lock.
    pub fn try_canonical_scene(&self) -> Result<&cad_kernel::CanonicalScene, String> {
        if let Some(entry) = self.cached_canonical.get() {
            return Ok(&entry.view);
        }
        let _init_guard = self.canonical_init_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = self.cached_canonical.get() {
            return Ok(&entry.view);
        }
        let pre_bytes = self.estimate_canonical_pre_bytes();
        let lease = crate::memory_budget::reserve_shared("scene canonical view", pre_bytes)?;
        let view = self.to_canonical_scene();
        let bytes = storage(&view.entities)
            + if Arc::ptr_eq(&view.entity_rtree, &self.entity_rtree) { 0 } else { view.entity_rtree.size() * 96 }
            + storage(&view.visual_styles)
            + view
                .visual_styles
                .iter()
                .map(|v| v.layer_name.capacity() + v.linetype_name.capacity())
                .sum::<usize>()
            + view
                .entities
                .iter()
                .map(|e| {
                    e.etype.capacity()
                        + e.layer.capacity()
                        + e.text.as_ref().map_or(0, String::capacity)
                })
                .sum::<usize>();
        if self
            .cached_canonical
            .set(LeasedCanonical {
                view,
                _lease: lease,
            })
            .is_ok()
        {
            self.charge_lazy_view(bytes);
        }
        Ok(&self.cached_canonical.get().unwrap().view)
    }

    /// Borrow the lazily materialized [`cad_kernel::CanonicalScene`] view (cached via `OnceLock`).
    /// Never bypasses memory budget with a full unbudgeted build: when budget admission fails,
    /// returns an honest empty degraded canonical view recording the budget reason.
    pub fn canonical_scene(&self) -> &cad_kernel::CanonicalScene {
        match self.try_canonical_scene() {
            Ok(v) => v,
            Err(reason) => {
                // A temporary admission failure must not publish an empty
                // scene to future fallible callers.
                self.unavailable_canonical
                    .get_or_init(|| {
                        let mut reasons = self.spline_errors.clone();
                        reasons.extend_from_slice(&self.projection_errors);
                        reasons.push(reason);
                        Box::new(cad_kernel::CanonicalScene::from_entities(
                                self.path.clone(),
                                self.active_layout.clone(),
                                self.ucs_deg,
                                Vec::new(),
                                Vec::new(),
                                Vec::new(),
                                cad_kernel::CanonicalDiagnostics {
                                    depth_truncated_count: self.depth_truncated_count,
                                    cycle_refs_count: self.cycle_refs_count,
                                    invalid_entities_skipped: self.invalid_entities_skipped,
                                    occluded_entities_count: self.occluded_entities_count,
                                    bbox_outliers_excluded: 0,
                                    degraded_reasons: reasons,
                                },
                            ))
                    })
                    .as_ref()
            }
        }
    }
    /// Return dimension protocol samples inside `bbox` (or all scene samples when `bbox` is `None`
    /// or no local dimensions fall inside `bbox`).
    pub fn dim_samples_for_bbox(&self, bbox: Option<[f64; 4]>) -> Vec<crate::DimScaleSample> {
        self.dim_samples_view(bbox).into_owned()
    }

    pub(crate) fn dim_samples_view(
        &self,
        bbox: Option<[f64; 4]>,
    ) -> std::borrow::Cow<'_, [crate::DimScaleSample]> {
        use std::borrow::Cow;
        let samples = self.dim_samples.as_slice();
        let Some(nb) = bbox.map(normalize_bbox) else {
            return Cow::Borrowed(samples);
        };
        let matches = |s: &crate::DimScaleSample| boxes_intersect(s.bbox, nb);
        let Some(start) = samples.iter().position(matches) else {
            // Preserve the global calibration fallback for an empty selection.
            return Cow::Borrowed(samples);
        };
        let tail = &samples[start..];
        let n = tail.iter().position(|s| !matches(s)).unwrap_or(tail.len());
        let rest = &tail[n..];
        let Some(next) = rest.iter().position(matches) else {
            return Cow::Borrowed(&tail[..n]);
        };
        Cow::Owned(tail[..n].iter().chain(rest[next..].iter().filter(|s| matches(s))).cloned().collect())
    }

    /// Local scale metric field `\hat{\lambda}(\Omega)` summary for `bbox`.
    pub fn calibrated_scale_for_bbox(
        &self,
        bbox: Option<[f64; 4]>,
    ) -> Option<crate::CalibratedScale> {
        let samples = self.dim_samples_view(bbox);
        let ratios: Vec<f64> = samples.iter().map(|s| s.dimlfac).collect();
        crate::compute_calibrated_scale_from_ratios(&ratios)
    }

    #[inline]
    pub fn space_scale(&self, space: &str) -> f64 {
        self.space_scales
            .get(space)
            .copied()
            .filter(|s| s.is_finite() && *s > 1e-12)
            .unwrap_or(1.0)
    }

    /// A complete layer pass also produces the whole-layout geometry. A
    /// whole-only pass cannot satisfy a subsequent layer request.
    pub fn try_closed_loops_all(&self) -> Result<&CachedAllLoops, String> {
        crate::cache_version::check_cancelled()?;
        let lookup = || self.cached_all_loops.get().or_else(|| self.cached_layer_loops.get());
        if let Some(entry) = lookup() {
            crate::cad_trace!("area.cache", "hit" => true, "layers" => false);
            return Ok(&entry.loops);
        }
        let _guard = crate::cache_version::wait_for_key(&self.loops_init_lock)?;
        if let Some(entry) = lookup() {
            return Ok(&entry.loops);
        }
        let loops = self.solve_layout(false)?;
        let bytes = loops.retained_bytes();
        let lease = crate::memory_budget::reserve_shared("cached closed loops", bytes)?;
        if self.cached_all_loops.set(LeasedAllLoops { loops, _lease: lease }).is_ok() {
            self.charge_lazy_view(bytes);
        }
        Ok(&self.cached_all_loops.get().unwrap().loops)
    }

    fn solve_layout(&self, layers: bool) -> Result<CachedAllLoops, String> {
        crate::cad_trace!("area.cache", "hit" => false, "layers" => layers);
        let plan = stitch::LinePlan::prepare(self, layers);
        let bytes = match &plan {
            Some(p) => estimate_loop_workspace(p.rows.iter().map(|&i| &self.entities[i]), layers)
                .saturating_add(p.retained_bytes()),
            None => estimate_loop_workspace(self.entities.iter(), layers),
        };
        let _workspace = crate::memory_budget::reserve("scene closed loops", bytes)?;
        let work = LoopWork::Reserved { layers, plan };
        let loops = compute_closed_loops_with_all_opts_budgeted(
            self, &[], None, None, false, false, work,
        );
        crate::cache_version::check_cancelled()?;
        Ok(loops)
    }

    fn layer_loops(&self) -> Result<std::borrow::Cow<'_, CachedAllLoops>, String> {
        use std::borrow::Cow;
        crate::cache_version::check_cancelled()?;
        if let Some(entry) = self.cached_layer_loops.get() {
            crate::cad_trace!("area.cache", "hit" => true, "layers" => true);
            return Ok(Cow::Borrowed(&entry.loops));
        }
        let _guard = crate::cache_version::wait_for_key(&self.loops_init_lock)?;
        if let Some(entry) = self.cached_layer_loops.get() {
            return Ok(Cow::Borrowed(&entry.loops));
        }
        let loops = self.solve_layout(true)?;
        // A layer-only failure must never suppress a valid whole-layout answer.
        if loops.degraded || loops.loops_incomplete || loops.total_net_area.is_none() {
            return Ok(Cow::Owned(loops));
        }
        let bytes = loops.retained_bytes();
        let Some(lease) = crate::memory_budget::try_shared(bytes) else {
            return Ok(Cow::Owned(loops));
        };
        if self.cached_layer_loops.set(LeasedAllLoops { loops, _lease: lease }).is_ok() {
            self.charge_lazy_view(bytes);
        }
        Ok(Cow::Borrowed(&self.cached_layer_loops.get().unwrap().loops))
    }

    /// Compatibility accessor. A transient failure must never initialize the scene cache.
    pub fn closed_loops_all(&self) -> &CachedAllLoops {
        static UNAVAILABLE: OnceLock<CachedAllLoops> = OnceLock::new();
        self.try_closed_loops_all().unwrap_or_else(|_| {
            UNAVAILABLE.get_or_init(|| CachedAllLoops::unavailable("loop_view_unavailable".into()))
        })
    }

    // The initializer runs only once. Do not touch other OnceLocks or drop a scene under the LRU lock.
    fn charge_lazy_view(&self, bytes: usize) {
        if let Some(cache) = SCENE_CACHE.get() {
            let budget = crate::parse_cache_budget_bytes("CADPEEK_SCENE_CACHE_MB", DEFAULT_SCENE_CACHE_MB);
            let removed = lock_scene_cache(cache).charge(self, bytes, budget);
            drop(removed);
        }
    }
}

fn storage<T>(items: &Vec<T>) -> usize {
    items.capacity().saturating_mul(std::mem::size_of::<T>())
}

fn strings(items: &Vec<String>) -> usize {
    storage(items) + items.iter().map(String::capacity).sum::<usize>()
}

// Owned buffers use capacity. R-tree nodes and B-tree overhead are estimates.
fn estimate_scene_bytes(scene: &NormalizedScene) -> usize {
    let mut spatial_bytes = spatial::SpatialBytes::default();
    // Rows, instance summaries and clip keys share paths. Count each allocation
    // once, even when nested INSERTs separate two uses of the same parent.
    let mut paths = rustc_hash::FxHashSet::default();
    let mut path_bytes = |path: &Arc<[String]>| {
        if path.is_empty() || !paths.insert(path.as_ptr()) { return 0; }
        2 * std::mem::size_of::<usize>() + std::mem::size_of_val(path.as_ref())
            + path.iter().map(String::capacity).sum::<usize>()
    };
    let mut attributes = rustc_hash::FxHashSet::default();
    let clip_bytes = scene.model_clips.iter().map(|(path, clip)| {
        std::mem::size_of::<(Arc<[String]>, ActiveClip)>()
            + path_bytes(path) + storage(&clip.ring.0)
            + std::mem::size_of::<geo::LineString<f64>>() + 2 * std::mem::size_of::<usize>()
    }).sum::<usize>();
    let mut bytes = clip_bytes + std::mem::size_of::<NormalizedScene>()
        + scene.path.capacity() + scene.active_layout.capacity()
        + scene.snapshot_version.as_deref().map_or(0, str::len)
        + strings(&scene.doc_reasons) + strings(&scene.missing_xref_blocks)
        + storage(&scene.xref_issues) + scene.xref_issues.iter()
            .map(|i| i.block_name.capacity() + strings(&i.first_insert_handle_path)).sum::<usize>()
        + storage(&scene.entities) + storage(&scene.block_instances) + storage(&scene.viewport_rows)
        + storage(&scene.dim_samples) + strings(&scene.spline_errors) + strings(&scene.projection_errors)
        + strings(&scene.missing_shx_fonts)
        + (scene.entity_rtree.size() + scene.block_rtree.size()) * 96
        + scene.text_rtree.size() * 64
        + scene.layers.states.capacity() * 64 + scene.layers.canonical_names.capacity() * 64;
    for e in &scene.entities {
        bytes += storage(&e.points) + storage(&e.seg_curvatures)
            + e.hatch_paths.as_deref().map_or(0, |paths|
                std::mem::size_of_val(paths) + std::mem::size_of_val(paths.ends.as_ref())
                + paths.metric.as_ref().map_or(0, |m| std::mem::size_of_val(m.indices.as_ref())))
            + path_bytes(&e.block_path) + path_bytes(&e.insert_handle_path)
            + e.handle_hex.capacity() + e.etype.capacity() + e.layer.capacity() + e.space.capacity()
            + e.text.as_ref().map_or(0, String::capacity) + e.sub_id.as_ref().map_or(0, String::capacity)
            + e.contributors.as_deref().map_or(0, |parts| {
                std::mem::size_of_val(parts) + storage(parts)
                    + parts.iter().map(|p| p.handle_hex.capacity() + p.etype.capacity()
                        + p.sub_id.as_ref().map_or(0, String::capacity)).sum::<usize>()
            })
            + e.projected_arc.as_deref().map_or(0, std::mem::size_of_val)
            + e.spatial.as_ref().map_or(0, |s| s.bytes(&mut spatial_bytes))
            + e.spline_map.as_deref().map_or(0, |m| std::mem::size_of_val(m) + m.heap_bytes())
            + e.curve_segments.as_deref().map_or(0, |v| {
                std::mem::size_of::<Vec<PolyCurveSeg>>()
                    + v.capacity() * std::mem::size_of::<PolyCurveSeg>()
            });
    }
    let mut insert_fields = rustc_hash::FxHashSet::default();
    for b in &scene.block_instances {
        if Arc::strong_count(&b.definition) == 1 || insert_fields.insert(Arc::as_ptr(&b.definition)) {
            bytes += std::mem::size_of::<InsertFields>() + 2 * std::mem::size_of::<usize>()
                + b.handle_hex.capacity() + b.block_name.capacity() + b.raw_block_name.capacity()
                + b.canonical_block.as_ref().map_or(0, String::capacity)
                + b.layer.capacity() + b.space.capacity();
        }
        bytes += path_bytes(&b.insert_handle_path)
            + if attributes.insert(Arc::as_ptr(&b.attribs)) {
                2 * std::mem::size_of::<usize>() + std::mem::size_of_val(b.attribs.as_ref())
                    + b.attribs.iter().map(|(k,v)| k.capacity() + v.capacity() + 80).sum::<usize>()
            } else { 0 };
    }
    bytes
}

use crate::cache_version::{FileVersion, KeyLocks, MAX_LOAD_ATTEMPTS};

#[derive(Clone, Debug, PartialEq, Eq)]
struct SceneKey {
    path: String,
    layout: String,
    auto_rotate: bool,
    policy: crate::fidelity_ext::XrefSandboxPolicy,
}

struct CachedSceneSlot {
    key: SceneKey,
    version: FileVersion,
    dependencies: Arc<crate::fidelity_ext::XrefDependencies>,
    est_bytes: usize,
    scene: Arc<NormalizedScene>,
}

type SceneLruCache = crate::cache_version::BudgetCache<CachedSceneSlot>;

impl crate::cache_version::CacheEntry for CachedSceneSlot {
    fn conflicts(&self, other: &Self) -> bool {
        self.key == other.key
    }

    fn estimated_bytes(&self) -> usize {
        self.est_bytes
    }
}

impl SceneLruCache {
    fn charge(&mut self, scene: &NormalizedScene, bytes: usize, budget: usize) -> Option<CachedSceneSlot> {
        let index = self.entries.iter().position(|s| std::ptr::eq(s.scene.as_ref(), scene))?;
        let slot = &mut self.entries[index];
        slot.est_bytes = slot.est_bytes.saturating_add(bytes);
        if self.total_bytes() > budget {
            return Some(self.entries.remove(index));
        }
        None
    }

    fn get_matching(&mut self, key: &SceneKey, version: FileVersion) -> Option<Arc<NormalizedScene>> {
        let slot = self.promote(|s| &s.key == key && s.version.same_content(version))?;
        slot.version = version;
        Some(Arc::clone(&slot.scene))
    }
}

static SCENE_CACHE: OnceLock<Mutex<SceneLruCache>> = OnceLock::new();
static SCENE_INFLIGHT_LOCKS: KeyLocks = KeyLocks::new();

fn lock_scene_cache(m: &Mutex<SceneLruCache>) -> std::sync::MutexGuard<'_, SceneLruCache> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn clear_scene_cache() {
    let evicted: Vec<CachedSceneSlot> = SCENE_CACHE
        .get()
        .map(|m| lock_scene_cache(m).clear())
        .unwrap_or_default();
    let large_evicted = evicted
        .iter()
        .any(|s| s.est_bytes >= SCENE_TRIM_EVICT_THRESHOLD_BYTES);
    drop(evicted);
    if large_evicted {
        crate::maybe_trim_heap(60_000);
    }
}

/// Load a scene from a stable snapshot. The per-key guard never holds the global LRU mutex.
pub fn load_or_build_scene_with_rotate(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
) -> Result<Arc<NormalizedScene>, String> {
    load_scene_snapshot(path_str, layout, auto_rotate, None)
}

// XREF search starts in the directory used to open the drawing. Resolve that
// directory once, without following a symlink at the drawing's own filename.
fn scene_host_path(path: &Path) -> PathBuf {
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        // Path::file_name strips trailing separators and "/." even on files.
        if !path.as_os_str().as_encoded_bytes().ends_with(name.as_encoded_bytes()) {
            return path.to_owned();
        }
        let dir = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        if let Ok(root) = std::fs::canonicalize(dir) {
            if root.to_str().is_some() {
                return root.join(name);
            }
        }
    }
    path.to_owned()
}

pub(crate) fn load_scene_snapshot(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    snapshot: Option<(&Arc<crate::doc_loader::CachedCadDoc>, FileVersion)>,
) -> Result<Arc<NormalizedScene>, String> {
    load_snapshot(path_str, layout, auto_rotate, snapshot, None)
}

struct QueryWindow {
    instances: bool,
    bounds: Option<[f64; 4]>,
    page: Option<array_page::Request>,
    total: std::cell::Cell<Option<usize>>,
    pruned: std::cell::Cell<bool>,
}

fn load_snapshot(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    snapshot: Option<(&Arc<crate::doc_loader::CachedCadDoc>, FileVersion)>,
    window: Option<&QueryWindow>,
) -> Result<Arc<NormalizedScene>, String> {
    let host = scene_host_path(Path::new(path_str));
    let path = host.as_path();
    let key = SceneKey {
        path: path.to_string_lossy().into_owned(),
        layout: if layout.trim().is_empty() { "auto" } else { layout }.to_owned(),
        auto_rotate,
        policy: crate::fidelity_ext::current_xref_sandbox_policy(path),
    };
    let budget = crate::parse_cache_budget_bytes("CADPEEK_SCENE_CACHE_MB", DEFAULT_SCENE_CACHE_MB);
    let cache = SCENE_CACHE.get_or_init(|| Mutex::new(SceneLruCache::new()));
    let generation = lock_scene_cache(cache).generation;
    let key_lock = SCENE_INFLIGHT_LOCKS.acquire(&format!("{key:?}"));
    let _guard = crate::cache_version::wait_for_key(&key_lock)?;
    for _ in 0..MAX_LOAD_ATTEMPTS {
        crate::cache_version::check_cancelled()?;
        if let Some(w) = window {
            w.total.set(None);
            w.pruned.set(false);
        }
        let allow_xref_cache = std::env::var_os("CADPEEK_XREF_CACHE").is_none_or(|v| v != "0");
        let previous = lock_scene_cache(cache).entries.iter()
            .find(|s| s.key == key).map(|s| (s.version, Arc::clone(&s.dependencies)));
        let mut known = None;
        if let Some((old, deps)) = previous {
            let version = FileVersion::read(path, Some(old))?;
            if snapshot.is_some_and(|(_, expected)| !expected.same_content(version)) {
                return Err("InputChanged: drawing changed after layout selection".into());
            }
            if budget != 0 && (allow_xref_cache || deps.is_empty())
                && old.same_content(version) && deps.is_current(&key.policy)
                && (deps.is_empty() || version.unchanged(path))
            {
                // Only this key's builder can insert. A concurrent clear/eviction
                // removes the slot, in which case we fall through to a fresh load.
                if let Some(hit) = lock_scene_cache(cache).get_matching(&key, version) {
                    return Ok(hit);
                }
            }
            known = Some(version);
        }
        let (cached, version) = if let Some((doc, version)) = snapshot {
            if !version.unchanged(path) {
                return Err("InputChanged: drawing changed after layout selection".into());
            }
            (Arc::clone(doc), version)
        } else {
            let (doc, _, version) = crate::doc_loader::load_versioned_doc(path_str, known)?;
            (doc, version)
        };
        let mut deps = crate::fidelity_ext::XrefDependencies::default();
        let mut failures = crate::fidelity_ext::XrefFailures::default();
        let xrefs = crate::fidelity_ext::resolve_xrefs_tracked(
            &cached.doc, path, crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH, &key.policy,
            Some(&mut deps), Some(&mut failures),
        );
        let mut scene = build_scene_with_diagnostics(
            &cached.doc, Some(path), &key.layout, auto_rotate, &default_shx_dirs(), &xrefs,
            Some(&failures), window.filter(|_| known.is_none()),
        )?;
        drop(failures);
        drop(xrefs);
        // A large drawing may have bypassed the document cache. Capture the
        // diagnostics from this snapshot before releasing its only owner.
        let blocked = scene.xref_issues.iter().filter(|i| matches!(
            i.reason, "sandbox_traversal" | "sandbox_absolute" | "disabled"
        )).count();
        crate::append_scene_doc_degraded_reasons(
            &mut scene.doc_reasons, &cached.probe, blocked,
            scene.active_layout.eq_ignore_ascii_case("Model"),
        );
        scene.query_enrich = Some(Arc::new(crate::v7_bridge::CachedQueryEnrich::from_doc(&cached.doc)));
        drop(cached);
        crate::cache_version::check_cancelled()?;
        if !deps.is_current(&key.policy) || !version.unchanged(path) {
            continue;
        }
        scene.path = key.path.clone();
        scene.snapshot_version = Some(deps.snapshot_token(version, &key.policy).into_boxed_str());
        let est_bytes = estimate_scene_bytes(&scene).saturating_add(deps.estimated_bytes());
        scene._mem_lease = crate::memory_budget::reserve_shared("cached scene", est_bytes)?;
        let cacheable = !deps.incomplete && (allow_xref_cache || deps.is_empty())
            && !window.is_some_and(|w| w.pruned.get());
        let dependencies = Arc::new(deps);
        let scene = Arc::new(scene);
        crate::cache_version::check_cancelled()?;
        let evicted = {
            let mut lru = lock_scene_cache(cache);
            if generation != lru.generation || !cacheable {
                Vec::new()
            } else {
                lru.insert_with_budget(CachedSceneSlot {
                    key, version, dependencies, est_bytes, scene: Arc::clone(&scene),
                }, budget)
            }
        };
        drop(_guard);
        let large = evicted.iter().any(|s| s.est_bytes >= SCENE_TRIM_EVICT_THRESHOLD_BYTES);
        drop(evicted);
        crate::maybe_trim_heap(if large { 60_000 } else { scene.entities.len() });
        return Ok(scene);
    }
    Err("InputChanged: file changed repeatedly during scene construction".to_owned())
}

/// Load (or hit [`SCENE_CACHE`]) with `auto_rotate = true`.
pub fn load_or_build_scene(path_str: &str, layout: &str) -> Result<Arc<NormalizedScene>, String> {
    load_or_build_scene_with_rotate(path_str, layout, true)
}

/// Non-building lookup of the cached query-enrichment payload from [`SCENE_CACHE`].
/// Used by paginated `cad_query` and CLI `query` responses to avoid falling back to
/// `load_cad_doc_cached` (which would re-parse large drawings excluded from the document cache).
pub fn peek_cached_query_enrich(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
) -> Option<Arc<crate::v7_bridge::CachedQueryEnrich>> {
    let host = scene_host_path(Path::new(path_str));
    let path = host.as_path();
    let key = SceneKey {
        path: path.to_string_lossy().into_owned(),
        layout: if layout.trim().is_empty() { "auto" } else { layout }.to_owned(),
        auto_rotate,
        policy: crate::fidelity_ext::current_xref_sandbox_policy(path),
    };
    let cache = SCENE_CACHE.get()?;
    let lru = lock_scene_cache(cache);
    lru.entries
        .iter()
        .find(|s| s.key == key)
        .and_then(|s| s.scene.query_enrich().cloned())
}

/// Non-building lookup matching any cached scene slot for `path_str` (used by CLI query
/// finalization when layout/rotation was resolved upstream).
pub fn peek_cached_query_enrich_for_file(
    path_str: &str,
) -> Option<Arc<crate::v7_bridge::CachedQueryEnrich>> {
    let host = scene_host_path(Path::new(path_str));
    let target = host.to_string_lossy();
    let cache = SCENE_CACHE.get()?;
    let lru = lock_scene_cache(cache);
    lru.entries
        .iter()
        .find(|s| s.key.path == target)
        .and_then(|s| s.scene.query_enrich().cloned())
}

/// Compute a unified snapshot token for `path` covering the host drawing, all recursively
/// resolved XREF file contents, unresolved/missing XREF entries, and the active XREF sandbox
/// policy. Reuses validated [`SCENE_CACHE`] dependency metadata on the hot path so cursor
/// pagination detects edits to either the host file or any attached XREF without duplicating
/// dependency resolution logic.
pub(crate) fn drawing_snapshot_version(path: &Path) -> Result<String, String> {
    // The request-scoped document loader matches the caller's original path.
    let requested = path.to_string_lossy();
    let host = scene_host_path(path);
    let path = host.as_path();
    let policy = crate::fidelity_ext::current_xref_sandbox_policy(path);
    let path_str = path.to_string_lossy();

    let cache = SCENE_CACHE.get_or_init(|| Mutex::new(SceneLruCache::new()));
    let cached_hint = {
        let lru = lock_scene_cache(cache);
        lru.entries
            .iter()
            .rev()
            .find(|s| s.key.policy == policy && s.key.path == path_str.as_ref())
            .map(|s| (s.version, Arc::clone(&s.dependencies)))
    };

    let mut known = None;
    if let Some((old, deps)) = cached_hint {
        let version = FileVersion::read(path, Some(old))?;
        if old.same_content(version)
            && deps.is_current(&policy)
            && (deps.is_empty() || version.unchanged(path))
        {
            return Ok(deps.snapshot_token(version, &policy));
        }
        known = Some(version);
    }

    for _ in 0..MAX_LOAD_ATTEMPTS {
        crate::cache_version::check_cancelled()?;
        let (cached, _, version) = crate::doc_loader::load_versioned_doc(&requested, known)?;
        let mut deps = crate::fidelity_ext::XrefDependencies::default();
        let _xrefs = crate::fidelity_ext::resolve_xrefs_tracked(
            &cached.doc,
            path,
            crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
            &policy,
            Some(&mut deps),
            None,
        );
        drop(_xrefs);
        drop(cached);
        crate::cache_version::check_cancelled()?;
        if deps.is_current(&policy) && version.unchanged(path) {
            return Ok(deps.snapshot_token(version, &policy));
        }
        known = Some(FileVersion::read(path, Some(version))?);
    }
    Err("InputChanged: drawing or attached XREFs changed repeatedly while computing snapshot version".to_owned())
}

// ===========================================================================
// Scene Normalization Engine
// ===========================================================================

use crate::geometry_core::dxftype_name;

fn build_style_font_map(doc: &CadDocument) -> HashMap<String, String> {
    let mut map = HashMap::with_capacity(doc.text_styles.len());
    for st in doc.text_styles.iter() {
        let font = if !st.font_file.trim().is_empty() {
            st.font_file.trim().to_string()
        } else if !st.big_font_file.trim().is_empty() {
            st.big_font_file.trim().to_string()
        } else {
            st.true_type_font.trim().to_string()
        };
        map.insert(st.name.to_ascii_lowercase(), font);
    }
    map
}

fn resolve_style_font<'a>(style_fonts: &'a HashMap<String, String>, style_name: &str) -> &'a str {
    style_fonts
        .get(&style_name.to_ascii_lowercase())
        .map(|s| s.as_str())
        .unwrap_or("")
}

pub(crate) fn viewport_model_to_paper_mat(vp: &Viewport) -> SceneMat2D {
    SceneMat2D::projected(viewport_placement(vp))
}

/// Compose DCS once, before projecting block-local geometry to paper.
pub(crate) fn viewport_placement(vp: &Viewport) -> Mat4 {
    let scale = if vp.view_height.abs() > 1e-9 {
        vp.height / vp.view_height
    } else {
        1.0
    };
    let camera = crate::rich_ir::explode_bridge::OrthoCamera3D::from_viewport(vp);
    let [ux, uy, uz] = camera.right;
    let [vx, vy, vz] = camera.up;
    let dcs = Mat4([
        ux, uy, uz, 0.,
        vx, vy, vz, 0.,
        0., 0., 1., 0.,
        0., 0., 0., 1.,
    ]);
    let target = vp.view_target;
    Mat4::translation(vp.center.x - scale * vp.view_center.x, vp.center.y - scale * vp.view_center.y, 0.)
        .mul(&Mat4::scale(scale, scale, 1.))
        .mul(&Mat4::rotation_z(-vp.twist_angle))
        .mul(&dcs)
        .mul(&Mat4::translation(-target.x, -target.y, -target.z))
}

pub(crate) fn is_renderable_ps_viewport(vp: &Viewport) -> bool {
    vp.id >= 2
        && vp.is_on()
        && !vp.status.is_off
        && !vp.off_screen
        && vp.dxf_status.map_or(true, |s| s > 0)
        && vp.width.is_finite()
        && vp.height.is_finite()
        && vp.view_height.is_finite()
        && vp.width > 1e-6
        && vp.height > 1e-6
        && vp.view_height > 1e-6
}

/// Single canonical PaperSpace non-rectangular `VPCLIP` polygon extractor (delegating to
/// `rich_ir::raster_vpclip::extract_viewport_clip_polygon` so `render`, `pdf`, `inspect`,
/// `query`, `measure`, `loops`, `audit`, and `diff` share 100% identical clipping).
#[inline]
pub(crate) fn extract_vp_clip_polygon_paper(doc: &CadDocument, vp: &Viewport) -> Option<Vec<[f64; 2]>> {
    crate::rich_ir::raster_vpclip::extract_viewport_clip_polygon(doc, vp)
}

fn bbox_passes_vp_clip(bb: [f64; 4], vp_box: [f64; 4], clip: Option<&ActiveClip>) -> bool {
    boxes_intersect(bb, vp_box) && clip.is_none_or(|c| c.passes_box(bb))
}

#[derive(Clone)]
pub(crate) struct ActiveClip {
    ring: Arc<geo::LineString<f64>>,
    inverted: bool,
}

impl ActiveClip {
    pub(crate) fn new(poly: Vec<[f64; 2]>, inverted: bool) -> Self {
        Self::from_slice(&poly, inverted)
    }

    fn from_slice(poly: &[[f64; 2]], inverted: bool) -> Self {
        let mut ring: geo::LineString = poly.iter().copied().collect();
        ring.close();
        Self { ring: Arc::new(ring), inverted }
    }

    pub(crate) fn passes(&self, x: f64, y: f64) -> bool {
        use geo::coordinate_position::{coord_pos_relative_to_ring, CoordPos};
        let inside = self.ring.0.len() >= 4
            && coord_pos_relative_to_ring(geo::Coord { x, y }, &self.ring) != CoordPos::Outside;
        inside != self.inverted
    }

    fn boundary_meets_box(&self, bbox: [f64; 4]) -> bool {
        use geo::Intersects;
        let rect = geo::Rect::new([bbox[0], bbox[1]], [bbox[2], bbox[3]]);
        self.ring.lines().any(|line| rect.intersects(&line))
    }

    pub(crate) fn passes_box(&self, bbox: [f64; 4]) -> bool {
        self.boundary_meets_box(bbox) || self.passes(bbox[0], bbox[1])
    }

    fn contains_box(&self, bbox: [f64; 4]) -> bool {
        // A box disjoint from the ring has a constant inside/outside classification.
        !self.boundary_meets_box(bbox) && self.passes(bbox[0], bbox[1])
    }

    /// Filter `bbox` against this clip (returning `None` if disjoint / completely excluded by an
    /// inverted clip) and clamp to the clip's finite AABB when non-inverted.
    pub(crate) fn clamp_box(&self, bbox: (f64, f64, f64, f64)) -> Option<(f64, f64, f64, f64)> {
        let arr = [bbox.0, bbox.1, bbox.2, bbox.3];
        if !arr.iter().all(|v| v.is_finite()) || bbox.0 > bbox.2 || bbox.1 > bbox.3 || !self.passes_box(arr) {
            return None;
        }
        if self.inverted {
            return Some(bbox);
        }
        let mut cx0 = f64::INFINITY;
        let mut cy0 = f64::INFINITY;
        let mut cx1 = f64::NEG_INFINITY;
        let mut cy1 = f64::NEG_INFINITY;
        for c in &self.ring.0 {
            if c.x.is_finite() && c.y.is_finite() {
                cx0 = cx0.min(c.x);
                cy0 = cy0.min(c.y);
                cx1 = cx1.max(c.x);
                cy1 = cy1.max(c.y);
            }
        }
        let ix0 = bbox.0.max(cx0);
        let iy0 = bbox.1.max(cy0);
        let ix1 = bbox.2.min(cx1);
        let iy1 = bbox.3.min(cy1);
        (ix0 <= ix1 && iy0 <= iy1 && ix0.is_finite() && iy0.is_finite() && ix1.is_finite() && iy1.is_finite())
            .then_some((ix0, iy0, ix1, iy1))
    }

    /// Exact 2D segment clipping across a chain of `ActiveClip`s (handling polygonal, rotated,
    /// and inverted `XCLIP`s) returning the tight AABB of surviving sub-segments.
    pub(crate) fn clip_segments_bbox(
        clips: &[Self],
        p0: (f64, f64),
        p1: (f64, f64),
    ) -> Option<(f64, f64, f64, f64)> {
        if !p0.0.is_finite() || !p0.1.is_finite() || !p1.0.is_finite() || !p1.1.is_finite() {
            return None;
        }
        if (p1.0 - p0.0).hypot(p1.1 - p0.1) <= 1e-12 {
            return clips.iter().all(|c| c.passes(p0.0, p0.1)).then_some((p0.0, p0.1, p0.0, p0.1));
        }
        let mut segs: Vec<Vec<[f64; 2]>> = vec![vec![[p0.0, p0.1], [p1.0, p1.1]]];
        for clip in clips {
            if clip.ring.0.len() < 4 {
                if !clip.inverted {
                    return None;
                }
                continue;
            }
            let raw_ring: Vec<[f64; 2]> = clip.ring.0[..clip.ring.0.len() - 1]
                .iter()
                .map(|c| [c.x, c.y])
                .collect();
            let ccw = ccw_ring(&raw_ring);
            let masks = [ccw.as_ref()];
            let rule = ClipRule {
                invert: clip.inverted,
                boundary_included: true,
            };
            let mut next_segs = Vec::new();
            for chain in segs {
                let clipped = chain.clip_by_as::<i64>(&masks, FillRule::NonZero, rule);
                for sub in clipped {
                    if sub.len() >= 2 {
                        next_segs.push(sub);
                    }
                }
            }
            if next_segs.is_empty() {
                return None;
            }
            segs = next_segs;
        }
        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        let mut any = false;
        for chain in segs {
            for [x, y] in chain {
                if x.is_finite() && y.is_finite() {
                    xmin = xmin.min(x);
                    ymin = ymin.min(y);
                    xmax = xmax.max(x);
                    ymax = ymax.max(y);
                    any = true;
                }
            }
        }
        (any && xmin <= xmax && ymin <= ymax).then_some((xmin, ymin, xmax, ymax))
    }
}

/// Single shared annotative-scale visibility & full 2D affine placement-override evaluator
/// consumed by `scene_ir`, `rich_ir`, and `inspect_engine`.
///
/// Returns `None` when the entity is annotative and hidden at `active_scale_name`; otherwise
/// returns `Some(SceneMat2D)` encoding the full per-scale override transform (`override_location`,
/// `override_rotation`, and `override_scale_factor`) around the entity's base anchor point.
#[inline]
pub fn evaluate_entity_annotative_mat2d(
    doc: &CadDocument,
    e: &EntityType,
    active_scale_name: &str,
) -> Option<SceneMat2D> {
    let c: &EntityCommon = e.common();
    if c.xdictionary_handle.is_none() {
        return Some(SceneMat2D::identity());
    }
    let anno = cad_enablers::evaluate_annotative_visibility_and_transform(doc, c, active_scale_name);
    if !anno.is_annotative {
        return Some(SceneMat2D::identity());
    }
    if !anno.visible {
        return None;
    }
    let base_info: Option<((f64, f64), f64, (f64, f64))> = match e {
        EntityType::Text(t) => Some(((t.insertion_point.x, t.insertion_point.y), t.rotation, (1.0, 1.0))),
        EntityType::MText(m) => Some(((m.insertion_point.x, m.insertion_point.y), m.rotation, (1.0, 1.0))),
        other if cad_kernel::is_insert(other) => {
            let ins = cad_kernel::as_insert(other).unwrap();
            Some((
                (ins.insert_point.x, ins.insert_point.y),
                ins.rotation,
                (ins.x_scale(), ins.y_scale()),
            ))
        }
        _ => None,
    };
    let Some(((bx, by), base_rot, (base_sx, base_sy))) = base_info else {
        return Some(SceneMat2D::identity());
    };
    let (tx_target, ty_target) = anno
        .override_location
        .filter(|loc| loc[0].is_finite() && loc[1].is_finite())
        .map(|loc| (loc[0], loc[1]))
        .unwrap_or((bx, by));
    let d_rot = anno
        .override_rotation
        .filter(|r| r.is_finite())
        .map(|r| r - base_rot)
        .unwrap_or(0.0);
    let (rsx, rsy) = anno
        .override_scale_factor
        .filter(|sf| sf[0].is_finite() && sf[1].is_finite() && sf[0].abs() > 1e-9 && sf[1].abs() > 1e-9)
        .map(|sf| {
            let sx = if base_sx.abs() > 1e-9 { sf[0] / base_sx } else { sf[0] };
            let sy = if base_sy.abs() > 1e-9 { sf[1] / base_sy } else { sf[1] };
            (sx, sy)
        })
        .unwrap_or((1.0, 1.0));
    let has_shift = (tx_target - bx).abs() > 1e-9 || (ty_target - by).abs() > 1e-9;
    let has_rot = d_rot.abs() > 1e-9;
    let has_scale = (rsx - 1.0).abs() > 1e-9 || (rsy - 1.0).abs() > 1e-9;
    if !has_shift && !has_rot && !has_scale {
        return Some(SceneMat2D::identity());
    }
    let cr = d_rot.cos();
    let sr = d_rot.sin();
    // M = T(target) * R(d_rot) * S(rsx, rsy) * T(-base)
    let a = cr * rsx;
    let b = -sr * rsy;
    let c_m = sr * rsx;
    let d = cr * rsy;
    Some(SceneMat2D {
        a,
        b,
        c: c_m,
        d,
        tx: tx_target - (a * bx + b * by),
        ty: ty_target - (c_m * bx + d * by),
    })
}

/// Backward-compatible wrapper returning only the `(dx, dy)` translation component.
#[inline]
pub fn evaluate_entity_annotative_shift(
    doc: &CadDocument,
    e: &EntityType,
    active_scale_name: &str,
) -> Option<(f64, f64)> {
    evaluate_entity_annotative_mat2d(doc, e, active_scale_name).map(|m| (m.tx, m.ty))
}

struct PreparedSceneXref<'a> {
    xref: &'a crate::fidelity_ext::ResolvedXref,
    layers: LayerTable,
    xclip: XClipIndex,
    sort_index: crate::rich_ir::SortOrderIndex<'a>,
    order: Option<std::borrow::Cow<'a, [Handle]>>,
    style_fonts: HashMap<String, String>,
    proxy_banners: crate::cad_protocol::ProxyBannerRegistry,
    anno_active_scale_name: String,
    children: HashMap<String, PreparedSceneXref<'a>>,
}

impl<'a> std::ops::Deref for PreparedSceneXref<'a> {
    type Target = crate::fidelity_ext::ResolvedXref;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.xref
    }
}

impl<'a> PreparedSceneXref<'a> {
    fn build_map(
        parent_layer_states: &HashMap<String, crate::LayerState>,
        resolved: &'a [crate::fidelity_ext::ResolvedXref],
    ) -> HashMap<String, Self> {
        let mut out = HashMap::with_capacity(resolved.len());
        for xr in resolved {
            let eff_states = crate::effective_xref_layer_states(parent_layer_states, xr);
            let sort_index = crate::rich_ir::SortOrderIndex::build(&xr.doc);
            let order = xr
                .doc
                .block_records
                .get("*Model_Space")
                .map(|ms| sort_index.handle_view(ms.handle, &ms.entity_handles));
            let children = Self::build_map(&eff_states, &xr.children);
            out.insert(
                xr.block_name.to_ascii_lowercase(),
                Self {
                    xref: xr,
                    layers: LayerTable::from_layer_states(&eff_states),
                    xclip: build_xclip_index(&xr.doc),
                    sort_index,
                    order,
                    style_fonts: build_style_font_map(&xr.doc),
                    proxy_banners: crate::cad_protocol::ProxyBannerRegistry::from_doc(&xr.doc),
                    anno_active_scale_name: cad_enablers::document_annotation_scale(&xr.doc).name,
                    children,
                },
            );
        }
        out
    }

    fn merge_canonical_layer_names(
        map: &HashMap<String, Self>,
        dst_canonical: &mut HashMap<String, String>,
    ) {
        for prep in map.values() {
            for (k, cname) in &prep.layers.canonical_names {
                dst_canonical.entry(k.clone()).or_insert_with(|| cname.clone());
            }
            Self::merge_canonical_layer_names(&prep.children, dst_canonical);
        }
    }
}

struct BuildCtx<'a> {
    window: Option<&'a QueryWindow>,
    page_cells: Option<array_page::Selection>,
    native_space: &'a str,
    doc: &'a CadDocument,
    placements: spatial::Placements,
    definitions: &'a mut spatial::Definitions,
    source_document_id: usize,
    document_ids: &'a BTreeMap<&'a Path, usize>,
    surfaces: &'a mut crate::rich_ir::explode_bridge::SurfaceCache,
    decode_ctx: Arc<crate::decode_ctx::DocDecodeCtx>,
    layers: &'a LayerTable,
    parent_nonplot: bool,
    parent_color: (u16, Option<[u8; 3]>),
    parent_layer_color: (u16, Option<[u8; 3]>),
    current_entity_color: (u16, Option<[u8; 3]>),
    xclip: &'a XClipIndex,
    model_clips: &'a mut BTreeMap<Arc<[String]>, ActiveClip>,
    sort_index: &'a crate::rich_ir::SortOrderIndex<'a>,
    style_fonts: &'a HashMap<String, String>,
    xrefs: &'a HashMap<String, PreparedSceneXref<'a>>,
    xref_failures: Option<&'a crate::fidelity_ext::XrefFailures>,
    xref_issues: &'a mut Vec<XrefIssue>,
    proxy_banners: crate::cad_protocol::ProxyBannerRegistry,
    /// Active `$CANNOSCALE` name for annotative entity visibility & per-scale placement overrides.
    anno_active_scale_name: String,
    entities: Vec<SceneEntity>,
    block_instances: Vec<BlockInstanceRow>,
    insert_handle_stack: Arc<[String]>,
    truncated: bool,
    depth_truncated_count: usize,
    cycle_refs_count: usize,
    invalid_entities_skipped: usize,
    missing_xrefs_count: usize,
    missing_xref_blocks: Vec<String>,
    spline_errors: std::collections::BTreeSet<&'static str>,
    projection_errors: BTreeMap<&'static str, usize>,
    dim_samples: Vec<crate::DimScaleSample>,
}

pub(crate) fn attdef_value(
    def: &acadrust::entities::AttributeDefinition,
    nested: bool,
) -> Result<&str, &'static str> {
    if def.flags.invisible {
        Err("attribute_hidden")
    } else if nested && !def.flags.constant {
        Err("attribute_definition")
    } else if nested || !def.default_value.trim().is_empty() {
        Ok(&def.default_value)
    } else {
        Ok(&def.tag)
    }
}

pub(crate) fn project_mask(world: &Mat4, vertices: &[acadrust::Vector3]) -> Vec<[f64; 2]> {
    vertices.iter().map(|p| {
        let (x, y) = world.apply_xyz_xy(p.x, p.y, p.z);
        [x, y]
    }).collect()
}

impl<'a> BuildCtx<'a> {
    fn skipped(&self, handle: u64, kind: &str, space: &str, reason: &str) {
        crate::cad_trace!("scene.skip", "document"=>self.source_document_id,
            "path"=>self.insert_handle_stack,"handle"=>format!("{handle:X}"),
            "type"=>kind,"space"=>space,"reason"=>reason);
    }

    fn passes_clips(&self, clips: &[ActiveClip], bbox: [f64; 4]) -> bool {
        clips.iter().all(|clip| clip.passes_box(bbox))
    }

    fn point_passes_clips(&self, clips: &[ActiveClip], wx: f64, wy: f64) -> bool {
        clips.iter().all(|clip| clip.passes(wx, wy))
    }

    fn push_entity(&mut self, mut ent: SceneEntity, clips: &[ActiveClip]) {
        if !ent.bbox.iter().all(|&v| crate::coord_is_valid(v))
            || !ent.length.is_finite()
            || ent.length > crate::MAX_SAFE_COORD * 4.0
            || !ent.area.is_finite()
        {
            self.invalid_entities_skipped += 1;
            self.skipped(ent.handle, &ent.etype, &ent.space, "invalid_geometry_or_metric");
            return;
        }
        if !clips.is_empty() {
            if ent.points.len() == 1 {
                if !self.point_passes_clips(clips, ent.points[0][0], ent.points[0][1]) {
                    self.skipped(ent.handle, &ent.etype, &ent.space, "xclip_point");
                    return;
                }
            } else if !self.passes_clips(clips, ent.bbox) {
                self.skipped(ent.handle, &ent.etype, &ent.space, "xclip_bounds");
                return;
            }
        }
        ent.source_document_id = self.source_document_id;
        ent.nonplot_in_source = self.parent_nonplot || !self.layers.is_plottable(&ent.layer);
        if ent.aci == 0 && ent.rgb.is_none() {
            ent.aci = self.current_entity_color.0;
            ent.rgb = self.current_entity_color.1;
        }
        if ent.insert_handle_path.is_empty() && !self.insert_handle_stack.is_empty() {
            ent.insert_handle_path = self.insert_handle_stack.clone();
        }
        self.entities.push(ent);
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_entity(
        &mut self,
        e: &'a EntityType,
        mat: Mat4,
        parent_layer: Option<&str>,
        space: &str,
        block_path: &Arc<[String]>,
        vp_frozen: Option<&HashSet<String>>,
        clips: &[ActiveClip],
        depth: usize,
        stack: &mut Vec<String>,
    ) -> Option<[f64; 4]> {
        let c: &EntityCommon = e.common();
        let skip = |reason: &str| {
            self.skipped(c.handle.value(), dxftype_name(e), space, reason);
            None
        };
        if crate::mcp_stdio::request_cancelled() {
            return skip("cancelled");
        }
        if c.invisible {
            return skip("entity_hidden");
        }
        let eff_layer = resolve_effective_layer_at_depth(&c.layer, parent_layer, depth);
        let inherited_parent = depth > 0
            && (c.layer.is_empty() || c.layer == "0")
            && parent_layer.is_some_and(|p| !p.is_empty());
        if !inherited_parent {
            if let Some(reason) = self.layers.hidden_reason(&eff_layer, vp_frozen) {
                return skip(reason);
            }
        }

        // Annotative scale visibility & full 2D affine override via shared single helper.
        let mut eff_mat = mat;
        let Some(anno_mat) =
            evaluate_entity_annotative_mat2d(self.doc, e, self.anno_active_scale_name.as_str())
        else {
            return skip("annotation_scale");
        };
        if !anno_mat.is_identity() {
            eff_mat = eff_mat.mul(&anno_mat.embedded());
        }

        let prev_nonplot = self.parent_nonplot;
        self.parent_nonplot = if inherited_parent {
            prev_nonplot
        } else {
            !self.layers.is_plottable(&eff_layer)
        };
        let prev_parent_color = self.parent_color;
        let prev_parent_layer_color = self.parent_layer_color;
        let prev_entity_color = self.current_entity_color;
        let eff_layer_color = if inherited_parent {
            self.layers
                .get(&eff_layer)
                .map(|ls| (ls.aci.clamp(1, 255) as u16, ls.true_color.map(|(r, g, b)| [r, g, b])))
                .unwrap_or(prev_parent_layer_color)
        } else {
            self.layers
                .get(&eff_layer)
                .map(|ls| (ls.aci.clamp(1, 255) as u16, ls.true_color.map(|(r, g, b)| [r, g, b])))
                .unwrap_or((7, None))
        };
        let resolved_color = match c.color {
            acadrust::Color::Rgb { r, g, b } => (7, Some([r, g, b])),
            acadrust::Color::ByBlock | acadrust::Color::Index(0) => prev_parent_color,
            acadrust::Color::ByLayer | acadrust::Color::None => eff_layer_color,
            acadrust::Color::Index(idx) => (u16::from(idx), None),
        };
        self.current_entity_color = resolved_color;

        if let Some(ins) = cad_kernel::as_insert(e) {
            self.parent_color = resolved_color;
            self.parent_layer_color = eff_layer_color;
            let res = self.visit_insert(
                ins,
                eff_mat,
                &eff_layer,
                space,
                block_path,
                vp_frozen,
                clips,
                depth,
                stack,
            );
            self.parent_nonplot = prev_nonplot;
            self.parent_color = prev_parent_color;
            self.parent_layer_color = prev_parent_layer_color;
            self.current_entity_color = prev_entity_color;
            return res;
        }
        let handle = c.handle.value();
        let handle_hex = format!("{handle:X}");
        let etype = dxftype_name(e).to_string();
        let first = self.entities.len();
        let mut placed_parts = None;
        let bounds = self.visit_leaf_entity(e, eff_mat, eff_layer, space, block_path, clips, handle, handle_hex, etype, &mut placed_parts);
        self.parent_nonplot = prev_nonplot;
        self.current_entity_color = prev_entity_color;
        if bounds.is_none() && self.entities.len() == first && crate::cad_trace::is_enabled() {
            let reason = match e {
                EntityType::AttributeDefinition(a) =>
                    attdef_value(a, !block_path.is_empty()).err().unwrap_or("empty_text"),
                EntityType::AttributeEntity(a) if a.flags.invisible => "attribute_hidden",
                EntityType::Text(_) | EntityType::MText(_) | EntityType::AttributeEntity(_) => "empty_text_or_invalid_anchor",
                EntityType::Line(_) | EntityType::Point(_) => "nonfinite_projection",
                EntityType::Circle(_) | EntityType::Arc(_) | EntityType::Ellipse(_) => "invalid_conic",
                EntityType::LwPolyline(_) | EntityType::Polyline2D(_) | EntityType::Polyline(_)
                    | EntityType::Polyline3D(_) => "insufficient_polyline_geometry",
                EntityType::Hatch(_) => "no_hatch_boundary",
                EntityType::Wipeout(_) => "invalid_mask_boundary",
                EntityType::Spline(_) => "no_spline_projection",
                EntityType::Leader(_) | EntityType::MultiLeader(_) => "no_leader_geometry",
                EntityType::Solid3D(_) | EntityType::Region(_) | EntityType::Surface(_)
                    | EntityType::Body(_) | EntityType::MLine(_) => "no_projected_fragments",
                EntityType::Unknown(_) | EntityType::Extended(_) => "no_proxy_geometry",
                _ => "no_usable_bounds",
            };
            self.skipped(handle, dxftype_name(e), space, reason);
        }
        // A viewport matrix includes a paper projection, not a model placement.
        if space == self.native_space && self.entities.len() > first {
            if let Some(source) = spatial::SpatialSource::capture(
                e, eff_mat, &mut self.placements, self.definitions, depth > 0, placed_parts,
            ) {
                for row in &mut self.entities[first + 1..] {
                    row.spatial = Some(source.clone());
                }
                self.entities[first].spatial = Some(source);
            } else if !eff_mat.0.iter().all(|v| v.is_finite()) {
                for row in &mut self.entities[first..] {
                    row.representation = Representation::InvalidPlacement;
                }
            }
        }
        bounds
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn visit_leaf_entity(
        &mut self,
        e: &'a EntityType,
        world: Mat4,
        eff_layer: String,
        space: &str,
        block_path: &Arc<[String]>,
        clips: &[ActiveClip],
        handle: u64,
        handle_hex: String,
        etype: String,
        placed_parts: &mut Option<crate::curves::SplineControls>,
    ) -> Option<[f64; 4]> {
        if cad_kernel::is_insert(e) {
            return None;
        }
        // Keep Z through the entire INSERT chain. Only planar consumers use the XY view.
        let mat = SceneMat2D::projected(world);
        let project = |p: acadrust::types::Vector3| world.apply_xyz_xy(p.x, p.y, p.z);
        match e {
            EntityType::Line(ln) => {
                let (x0, y0) = project(ln.start);
                let (x1, y1) = project(ln.end);
                if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
                    return None;
                }
                let pts = vec![[x0, y0], [x1, y1]];
                let bbox = bbox_from_points(&pts)?;
                // Translation can erase a short edge from the placed endpoints.
                let delta = world.transform_vector(ln.end - ln.start);
                let len = delta.x.hypot(delta.y);
                let rot_deg = delta.y.atan2(delta.x).to_degrees();
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: rot_deg,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Point(pt) => {
                let (wx, wy) = project(pt.location);
                if !wx.is_finite() || !wy.is_finite() {
                    return None;
                }
                let bbox = [wx, wy, wx, wy];
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: vec![[wx, wy]],
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::LwPolyline(lp) => {
                return self.visit_planar_polyline(
                    lp.vertices.iter().map(|v| ((v.location.x, v.location.y), v.bulge)).collect(),
                    lp.is_closed, lp.normal, lp.elevation, world,
                    handle, handle_hex, etype, eff_layer, space, block_path, clips,
                );
            }
            EntityType::Polyline2D(p2) => {
                return self.visit_planar_polyline(
                    p2.vertices.iter().map(|v| ((v.location.x, v.location.y), v.bulge)).collect(),
                    p2.flags.is_closed(), p2.normal, p2.elevation, world,
                    handle, handle_hex, etype, eff_layer, space, block_path, clips,
                );
            }
            EntityType::Polyline(p) => {
                if p.vertices.is_empty() {
                    return None;
                }
                let raw: Vec<((f64, f64), f64)> = p
                    .vertices
                    .iter()
                    .map(|v| ((v.location.x, v.location.y), 0.0))
                    .collect();
                let closed = p.flags.is_closed();
                let (pts, len, area) =
                    tessellate_poly_world(&raw, closed, acadrust::types::Vector3::UNIT_Z, &mat);
                let bbox = bbox_from_points(&pts)?;
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area,
                        closed,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Polyline3D(p3) => {
                if p3.vertices.len() < 2 {
                    return None;
                }
                let pts: Vec<[f64; 2]> = p3
                    .vertices
                    .iter()
                    .map(|v| {
                        let (wx, wy) = project(v.position);
                        [wx, wy]
                    })
                    .collect();
                let bbox = bbox_from_points(&pts)?;
                let closed = p3.flags.closed;
                let len = polyline_perimeter(&pts, closed);
                let area = if closed {
                    contour_signed_area(&pts).abs()
                } else {
                    0.0
                };
                self.push_entity(
                    SceneEntity {
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area,
                        closed,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Circle(_) | EntityType::Arc(_) | EntityType::Ellipse(_) => {
                let m = world;
                let arc = match e {
                    EntityType::Circle(ci) => m.project_circle(ci.center, ci.radius, ci.normal, 0.0, TAU),
                    EntityType::Arc(ar) => m.project_circle(
                        ar.center, ar.radius, ar.normal, ar.start_angle, ar.end_angle,
                    ),
                    EntityType::Ellipse(el) => m.project_ellipse(el),
                    _ => unreachable!(),
                }?;
                let geometry = conic_geometry(arc, &mut self.definitions.curves)?;
                let bbox = geometry.bbox;
                let rotation_deg = if matches!(e, EntityType::Ellipse(_)) {
                    arc.u.1.atan2(arc.u.0).to_degrees()
                } else {
                    0.0
                };
                self.push_entity(
                    SceneEntity {
                        handle, handle_hex, etype, layer: eff_layer, space: space.to_string(),
                        block_path: Arc::clone(block_path), rotation_deg, ..geometry
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Spline(sp) => {
                let xy = |plans: &mut crate::curves::SplinePlans| plans.trace(sp, |p| {
                    let (x, y) = project(p);
                    acadrust::types::Vector3::new(x, y, 0.0)
                });
                let traced = if space == self.native_space {
                    match self.definitions.curves.splines().placed(sp, world) {
                        Ok((trace, controls)) => {
                            *placed_parts = Some(controls);
                            Ok(trace)
                        }
                        // A vertical overflow need not invalidate a finite XY projection.
                        Err("spline_nonfinite") => xy(self.definitions.curves.splines()),
                        Err(reason) => Err(reason),
                    }
                } else {
                    xy(self.definitions.curves.splines())
                };
                let trace = match traced {
                    Ok(trace) => trace,
                    Err(reason) => {
                        self.invalid_entities_skipped += 1;
                        self.spline_errors.insert(reason);
                        return None;
                    }
                };
                let split = trace.parts.len() > 1;
                let closed = crate::curves::spline_closed(sp, trace.parts.len());
                let mut bounds: Option<[f64; 4]> = None;
                for part in trace.parts {
                    if let Some(reason) = part.parameters.metric_error {
                        self.spline_errors.insert("spline_metric_world_fallback");
                        self.spline_errors.insert(reason);
                    }
                    let part_id = part.parameters.part_index;
                    let pts: Vec<_> = part.points.into_iter().map(|p| [p.x, p.y]).collect();
                    let bbox = bbox_from_points(&pts)?;
                    bounds = Some(match bounds {
                        None => bbox,
                        Some(b) => [
                            b[0].min(bbox[0]), b[1].min(bbox[1]),
                            b[2].max(bbox[2]), b[3].max(bbox[3]),
                        ],
                    });
                    let mut length = part.length_xy;
                    if closed {
                        let (a, b) = match part.parameters.metric_controls.as_deref() {
                            Some([a, .., b]) => ([a[0], a[1]], [b[0], b[1]]),
                            _ => (pts[0], pts[pts.len() - 1]),
                        };
                        length += (b[0] - a[0]).hypot(b[1] - a[1]);
                    }
                    let area = if closed {
                        part.parameters.signed_chord_area()
                            .unwrap_or_else(|| contour_signed_area(&pts)).abs()
                    } else { 0.0 };
                    self.push_entity(
                        SceneEntity {
                            handle,
                            handle_hex: handle_hex.clone(),
                            etype: etype.clone(),
                            layer: eff_layer.clone(),
                            space: space.to_string(),
                            block_path: Arc::clone(block_path),
                            sub_id: split.then(|| format!("span{part_id}")),
                            spline_map: Some(Box::new(part.parameters)),
                            bbox,
                            points: pts,
                            length,
                            area,
                            closed,
                            ..Default::default()
                        },
                        clips,
                    );
                }
                return bounds;
            }
            EntityType::Solid(so) => {
                let raw = [
                    so.first_corner,
                    so.second_corner,
                    so.fourth_corner,
                    so.third_corner,
                ];
                let pts: Vec<[f64; 2]> = raw
                    .iter()
                    .map(|p| {
                        let (wx, wy) = world.apply_ocs_xy(so.normal, p.x, p.y, p.z);
                        [wx, wy]
                    })
                    .collect();
                let bbox = bbox_from_points(&pts)?;
                let len = polyline_perimeter(&pts, true);
                let area = contour_signed_area(&pts).abs();
                self.push_entity(
                    SceneEntity {
                        representation: Representation::SolidCorners,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area,
                        closed: true,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Wipeout(w) => {
                let verts = w.world_boundary_vertices();
                if verts.len() < 3 {
                    return None;
                }
                let pts = project_mask(&world, &verts);
                let bbox = bbox_from_points(&pts)?;
                let len = polyline_perimeter(&pts, true);
                let area = contour_signed_area(&pts).abs();
                self.push_entity(
                    SceneEntity {
                        representation: Representation::MaskBoundary,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area,
                        closed: true,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Hatch(h) => {
                let plane = crate::hatch_plane(h, &world);
                let (all_pts, paths, hatch_geom, area) = measure_hatch(h, &plane);
                let bbox = bbox_from_points(&all_pts)?;
                self.push_entity(
                    SceneEntity {
                        representation: Representation::HatchBoundary,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: all_pts,
                        hatch_paths: Some(paths),
                        hatch: Some(hatch_geom),
                        length: 0.0,
                        area,
                        closed: true,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Text(t) => {
                return self.visit_text(
                    t,
                    handle,
                    handle_hex,
                    etype,
                    eff_layer,
                    space,
                    block_path,
                    &mat,
                    clips,
                );
            }
            EntityType::MText(m) => {
                return self.visit_mtext(
                    m,
                    handle,
                    handle_hex,
                    etype,
                    eff_layer,
                    space,
                    block_path,
                    &mat,
                    clips,
                );
            }
            EntityType::AttributeEntity(att) => {
                return self.visit_attrib(
                    att,
                    handle,
                    handle_hex,
                    etype,
                    eff_layer,
                    space,
                    block_path,
                    &mat,
                    clips,
                );
            }
            EntityType::AttributeDefinition(attdef) => {
                let emit_const = !block_path.is_empty();
                let raw_val = match attdef_value(attdef, emit_const) {
                    Ok(value) => value,
                    Err(_) => return None,
                };
                let font = resolve_style_font(self.style_fonts, &attdef.text_style);
                let txt = self
                    .decode_ctx
                    .extract_attdef_text(self.doc, attdef, font, raw_val);
                if !txt.is_empty() {
                    let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(
                        attdef.normal,
                        attdef.insertion_point.x,
                        attdef.insertion_point.y,
                        attdef.insertion_point.z,
                    );
                    let (wx, wy) = mat.apply(ox, oy);
                    let h = attdef.height.abs() * mat.scale_est().max(1e-6);
                    let w = crate::estimate_cad_text_width(&txt, h.max(1e-4), attdef.width_factor.abs().max(0.1));
                    let bbox = [wx, wy, wx + w.max(h * 0.5), wy + h.max(1e-4)];
                    let attdef_rot_deg =
                        effective_text_rotation_wcs_rad(&mat, attdef.normal, attdef.rotation)
                            .to_degrees();
                    self.push_entity(
                        SceneEntity {
                            representation: Representation::TextAnchor,
                            handle,
                            handle_hex,
                            etype: if emit_const { "ATTRIB" } else { "ATTDEF" }.to_string(),
                            layer: eff_layer,
                            space: space.to_string(),
                            block_path: Arc::clone(block_path),
                            bbox,
                            text: Some(txt),
                            points: vec![[wx, wy]],
                            length: 0.0,
                            area: 0.0,
                            closed: false,
                            height: h,
                            rotation_deg: attdef_rot_deg,
                            ..Default::default()
                        },
                        clips,
                    );
                    return Some(bbox);
                }
                return None;
            }
            EntityType::Helix(hx) => {
                let mut local = crate::curves::eval_spline_2d(&hx.spline);
                if local.len() < 2 && hx.radius.abs() > 1e-6 {
                    let turns = hx.turns.abs().clamp(0.25, 64.0);
                    let steps = ((turns * 24.0).round() as usize).clamp(16, 512);
                    let r0 = (hx.start_point.x - hx.axis_base_point.x)
                        .hypot(hx.start_point.y - hx.axis_base_point.y)
                        .max(1e-6);
                    let r1 = hx.radius.abs();
                    let a0 = (hx.start_point.y - hx.axis_base_point.y)
                        .atan2(hx.start_point.x - hx.axis_base_point.x);
                    let dir = if hx.handedness { 1.0 } else { -1.0 };
                    local = (0..=steps)
                        .map(|i| {
                            let t = i as f64 / steps as f64;
                            let r = r0 + (r1 - r0) * t;
                            let ang = a0 + dir * t * turns * std::f64::consts::TAU;
                            (
                                hx.axis_base_point.x + r * ang.cos(),
                                hx.axis_base_point.y + r * ang.sin(),
                            )
                        })
                        .collect();
                }
                if local.len() < 2 {
                    return None;
                }
                let pts: Vec<[f64; 2]> = local
                    .into_iter()
                    .map(|(x, y)| {
                        let (wx, wy) = mat.apply(x, y);
                        [wx, wy]
                    })
                    .collect();
                let bbox = bbox_from_points(&pts)?;
                let len = polyline_perimeter(&pts, false);
                self.push_entity(
                    SceneEntity {
                        representation: Representation::SampledHelix,
                        handle,
                        handle_hex,
                        etype: "HELIX".to_string(),
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Shape(shp) => {
                let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(
                    shp.normal,
                    shp.insertion_point.x,
                    shp.insertion_point.y,
                    shp.insertion_point.z,
                );
                let (wx, wy) = mat.apply(ox, oy);
                let sz = shp.size.abs() * mat.scale_est().max(1e-6);
                let r = (sz * 0.5).max(1e-4);
                let pts = vec![[wx, wy - r], [wx + r, wy], [wx, wy + r], [wx - r, wy]];
                let bbox = [wx - r, wy - r, wx + r, wy + r];
                let lbl = shp.shape_name.trim();
                self.push_entity(
                    SceneEntity {
                        representation: Representation::ShapeAnchor,
                        handle,
                        handle_hex,
                        etype: "SHAPE".to_string(),
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: (!lbl.is_empty()).then(|| lbl.to_string()),
                        points: pts,
                        length: 0.0,
                        area: 0.0,
                        closed: true,
                        height: 0.0,
                        rotation_deg: shp.rotation.to_degrees(),
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Dimension(d) => {
                return self.visit_dimension(
                    e,
                    d,
                    handle,
                    handle_hex,
                    etype,
                    eff_layer,
                    space,
                    block_path,
                    &mat,
                    clips,
                );
            }
            EntityType::MultiLeader(ml) => {
                let ex = crate::entity_geom::leader::extract_multileader(
                    ml,
                    &self.decode_ctx,
                    mat.scale_est(),
                    |x, y| mat.apply(x, y),
                )?;
                let bbox = ex.bbox;
                self.push_entity(
                    SceneEntity {
                        representation: Representation::Leader,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: if ex.text.is_empty() { None } else { Some(ex.text) },
                        points: ex.points,
                        multileader: Some(Box::new(ex.geom)),
                        length: ex.total_length,
                        area: 0.0,
                        closed: false,
                        height: ex.text_height,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Leader(ld) => {
                if ld.vertices.len() < 2 {
                    return None;
                }
                let pts: Vec<[f64; 2]> = ld
                    .vertices
                    .iter()
                    .map(|v| {
                        let (wx, wy) = mat.apply(v.x, v.y);
                        [wx, wy]
                    })
                    .collect();
                let bbox = bbox_from_points(&pts)?;
                let len = polyline_perimeter(&pts, false);
                self.push_entity(
                    SceneEntity {
                        representation: Representation::Leader,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: pts,
                        length: len,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Ray(r) => {
                let (wx, wy) = mat.apply(r.base_point.x, r.base_point.y);
                let bbox = [wx, wy, wx, wy];
                self.push_entity(
                    SceneEntity {
                        representation: Representation::InfiniteLineAnchor,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: vec![[wx, wy]],
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::XLine(xl) => {
                let (wx, wy) = mat.apply(xl.base_point.x, xl.base_point.y);
                let bbox = [wx, wy, wx, wy];
                self.push_entity(
                    SceneEntity {
                        representation: Representation::InfiniteLineAnchor,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: vec![[wx, wy]],
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Table(tbl) => {
                // Use the exact same `MergedTableLayout` (honoring `horizontal_direction`,
                // row flow direction, and merges) for BOTH `ACAD_TABLE` extent bbox and
                // `ACAD_TABLE_CELL` boxes so query/inspect/render agree (#5.5).
                let layout_opt =
                    crate::hatch_table::MergedTableLayout::from_table_with_doc(Some(self.doc), tbl);
                let (pts, bbox) = if let Some(ref layout) = layout_opt {
                    let nr = layout.ys.len().saturating_sub(1);
                    let nc = layout.xs.len().saturating_sub(1);
                    let mut x0 = f64::INFINITY;
                    let mut y0 = f64::INFINITY;
                    let mut x1 = f64::NEG_INFINITY;
                    let mut y1 = f64::NEG_INFINITY;
                    if nr > 0 && nc > 0 {
                        for &(r, c) in &[
                            (0, 0),
                            (0, nc - 1),
                            (nr - 1, 0),
                            (nr - 1, nc - 1),
                        ] {
                            let cb = layout.cell_bounds(r, c, |x, y| mat.apply(x, y));
                            x0 = x0.min(cb[0]);
                            y0 = y0.min(cb[1]);
                            x1 = x1.max(cb[2]);
                            y1 = y1.max(cb[3]);
                        }
                    }
                    if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                        (vec![[x0, y0], [x1, y1]], [x0, y0, x1, y1])
                    } else {
                        let (wx, wy) = mat.apply(tbl.insertion_point.x, tbl.insertion_point.y);
                        let w: f64 = tbl.columns.iter().map(|col| col.width.max(0.0)).sum();
                        let h: f64 = tbl.rows.iter().map(|row| row.height.max(0.0)).sum();
                        let (wx2, wy2) =
                            mat.apply(tbl.insertion_point.x + w, tbl.insertion_point.y - h);
                        let pts = vec![[wx, wy], [wx2, wy2]];
                        let bb = bbox_from_points(&pts)?;
                        (pts, bb)
                    }
                } else {
                    let (wx, wy) = mat.apply(tbl.insertion_point.x, tbl.insertion_point.y);
                    let w: f64 = tbl.columns.iter().map(|col| col.width.max(0.0)).sum();
                    let h: f64 = tbl.rows.iter().map(|row| row.height.max(0.0)).sum();
                    let (wx2, wy2) =
                        mat.apply(tbl.insertion_point.x + w, tbl.insertion_point.y - h);
                    let pts = vec![[wx, wy], [wx2, wy2]];
                    let bb = bbox_from_points(&pts)?;
                    (pts, bb)
                };
                self.push_entity(
                    SceneEntity {
                        representation: Representation::TableExtent,
                        handle,
                        handle_hex: handle_hex.clone(),
                        etype,
                        layer: eff_layer.clone(),
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: None,
                        points: pts,
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    clips,
                );
                // Emit individual non-empty table cells as ACAD_TABLE_CELL text entities so
                // `query --type ANY_TEXT` matches `inspect.texts_total` losslessly.
                let Some(layout) = layout_opt else {
                    return Some(bbox);
                };
                for (r_idx, row) in tbl.rows.iter().enumerate() {
                    let rh = (layout.ys[r_idx + 1] - layout.ys[r_idx]).abs();
                    for (c_idx, cell) in row.cells.iter().enumerate() {
                        let ctxt = crate::resolve_table_cell_text(self.doc, cell);
                        if !ctxt.is_empty() {
                            let cell_bb = layout.cell_bounds(r_idx, c_idx, |x, y| mat.apply(x, y));
                            let cx = 0.5 * (cell_bb[0] + cell_bb[2]);
                            let cy = 0.5 * (cell_bb[1] + cell_bb[3]);
                            self.push_entity(
                                SceneEntity {
                                    representation: Representation::TableCell,
                                    handle,
                                    handle_hex: handle_hex.clone(),
                                    etype: "ACAD_TABLE_CELL".to_string(),
                                    layer: eff_layer.clone(),
                                    space: space.to_string(),
                                    block_path: Arc::clone(block_path),
                                    sub_id: Some(format!("r{r_idx}c{c_idx}")),
                                    bbox: cell_bb,
                                    text: Some(ctxt),
                                    points: vec![[cx, cy]],
                                    length: 0.0,
                                    area: 0.0,
                                    closed: false,
                                    height: (rh * mat.scale_est()).abs(),
                                    rotation_deg: 0.0,
                                    ..Default::default()
                                },
                                clips,
                            );
                        }
                    }
                }
                return Some(bbox);
            }
            EntityType::Solid3D(_)
            | EntityType::Region(_)
            | EntityType::Surface(_)
            | EntityType::Body(_)
            | EntityType::MLine(_) => {
                let (exploded, complete) = self.surfaces.expand(e);
                if !complete {
                    let reason = if matches!(e, EntityType::MLine(_)) {
                        "mline_projection_incomplete"
                    } else {
                        "acis_projection_incomplete"
                    };
                    *self.projection_errors.entry(reason).or_default() += 1;
                }
                let cam = crate::rich_ir::explode_bridge::OrthoCamera3D::from_linear_transform(&world);
                let mut merged_bbox: Option<[f64; 4]> = None;
                let separate_conics = matches!(e, EntityType::Solid3D(_));
                if separate_conics {
                    let m = world;
                    for (part, el) in exploded.conics() {
                        if crate::mcp_stdio::request_cancelled() {
                            return None;
                        }
                        let Some(geometry) = m.project_ellipse(el).and_then(|arc| conic_geometry(arc, &mut self.definitions.curves)) else {
                            self.invalid_entities_skipped += 1;
                            continue;
                        };
                        let bb = geometry.bbox;
                        merged_bbox = Some(merged_bbox.map_or(bb, |prev| union_box(prev, bb)));
                        self.push_entity(SceneEntity {
                            representation: Representation::Exploded { complete },
                            handle, handle_hex: handle_hex.clone(), etype: etype.clone(),
                            layer: eff_layer.clone(), space: space.to_string(),
                            sub_id: Some(exploded.sub_id(part, 0)),
                            block_path: Arc::clone(block_path), ..geometry
                        }, clips);
                    }
                }
                for (part, fragment, (mut world_pts, sub_closed)) in exploded.projected(&cam, separate_conics) {
                    if crate::mcp_stdio::request_cancelled() {
                        return None;
                    }
                    world_pts.retain_mut(|p| {
                        p[0] += mat.tx;
                        p[1] += mat.ty;
                        p[0].is_finite() && p[1].is_finite()
                    });
                    if world_pts.len() < 2 {
                        continue;
                    }
                    let Some(sub_bbox) = bbox_from_points(&world_pts) else {
                        continue;
                    };
                    let mut seg_len = polyline_perimeter(&world_pts, false);
                    let is_closed = sub_closed && world_pts.len() >= 3;
                    if is_closed {
                        let first = world_pts[0];
                        let last = world_pts[world_pts.len() - 1];
                        let d_close = (first[0] - last[0]).hypot(first[1] - last[1]);
                        if d_close > 1e-9 {
                            seg_len += d_close;
                        }
                    }
                    let seg_area = if is_closed {
                        contour_signed_area(&world_pts).abs()
                    } else {
                        0.0
                    };
                    merged_bbox = Some(merged_bbox.map_or(sub_bbox, |bb| union_box(bb, sub_bbox)));
                    self.push_entity(
                        SceneEntity {
                            representation: Representation::Exploded { complete },
                            handle,
                            handle_hex: handle_hex.clone(),
                            etype: etype.clone(),
                            layer: eff_layer.clone(),
                            space: space.to_string(),
                            block_path: Arc::clone(block_path),
                            bbox: sub_bbox,
                            sub_id: Some(exploded.sub_id(part, fragment)),
                            text: None,
                            points: world_pts,
                            length: seg_len,
                            area: seg_area,
                            closed: is_closed,
                            height: 0.0,
                            rotation_deg: 0.0,
                            ..Default::default()
                        },
                        clips,
                    );
                }
                return merged_bbox;
            }
            EntityType::Tolerance(tol) => {
                let txt = crate::protocol::tolerance_display(&self.decode_ctx, &tol.text);
                let (wx, wy) = mat.apply(tol.insertion_point.x, tol.insertion_point.y);
                if !wx.is_finite() || !wy.is_finite() {
                    return None;
                }
                let h = (crate::tolerance_text_height_world(self.doc) * mat.scale_est()).max(1e-5);
                let est_w = crate::estimate_cad_text_width(&txt, h, 0.85).max(h);
                let rot_rad = effective_text_rotation_wcs_rad(
                    &mat,
                    acadrust::types::Vector3::UNIT_Z,
                    tol.direction.y.atan2(tol.direction.x),
                );
                let bbox = [wx, wy - 0.5 * h, wx + est_w, wy + 0.5 * h];
                self.push_entity(
                    SceneEntity {
                        representation: Representation::Tolerance,
                        handle,
                        handle_hex,
                        etype,
                        layer: eff_layer,
                        space: space.to_string(),
                        block_path: Arc::clone(block_path),
                        bbox,
                        text: (!txt.is_empty()).then_some(txt),
                        points: vec![[wx, wy]],
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: h,
                        rotation_deg: rot_rad.to_degrees(),
                        ..Default::default()
                    },
                    clips,
                );
                return Some(bbox);
            }
            EntityType::Unknown(_) | EntityType::Extended(_) => {
                if let Some(dec) = crate::protocol::decode_single_tarch_dxf_entity(e) {
                    if let Some(shape) = dec.outline() {
                        let pts: Vec<[f64;2]> = shape.points.into_iter()
                            .map(|[x,y]| mat.apply(x,y).into()).collect();
                        let closed = shape.closed;
                        let len = polyline_perimeter(&pts, closed);
                        let area = if closed { contour_signed_area(&pts).abs() } else { 0. };
                        let bbox = bbox_from_points(&pts)?;
                        self.push_entity(
                            SceneEntity {
                                representation: Representation::DecodedProxy,
                                handle,
                                handle_hex,
                                etype: dec.dxf_class,
                                layer: eff_layer,
                                space: space.to_string(),
                                block_path: Arc::clone(block_path),
                                bbox,
                                text: dec.label.filter(|s| !s.trim().is_empty()),
                                points: pts,
                                length: len,
                                area,
                                closed,
                                height: 0.0,
                                rotation_deg: dec.rotation_deg.unwrap_or(0.0),
                                ..Default::default()
                            },
                            clips,
                        );
                        return Some(bbox);
                    }
                }
                if let Some(pf) =
                    crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, &self.decode_ctx)
                {
                    if !pf.is_placeholder {
                        let mut merged_bbox: Option<[f64; 4]> = None;
                        let merge_bb = |acc: &mut Option<[f64; 4]>, b: [f64; 4]| {
                            *acc = Some(match *acc {
                                Some(c) => [
                                    c[0].min(b[0]),
                                    c[1].min(b[1]),
                                    c[2].max(b[2]),
                                    c[3].max(b[3]),
                                ],
                                None => b,
                            });
                        };
                        for (index, poly) in pf.polylines.iter().enumerate() {
                            let wpts: Vec<[f64; 2]> = poly
                                .iter()
                                .filter_map(|&(x, y)| {
                                    let (wx, wy) = mat.apply(x, y);
                                    (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
                                })
                                .collect();
                            if wpts.len() >= 2 {
                                if let Some(pb) = bbox_from_points(&wpts) {
                                    let seg_len = polyline_perimeter(&wpts, false);
                                    merge_bb(&mut merged_bbox, pb);
                                    self.push_entity(
                                        SceneEntity {
                                            representation: Representation::ProxyStroke,
                                            handle,
                                            handle_hex: handle_hex.clone(),
                                            etype: "ACAD_PROXY_ENTITY".to_string(),
                                            sub_id: Some(format!("p{index:08X}")),
                                            layer: eff_layer.clone(),
                                            space: space.to_string(),
                                            block_path: Arc::clone(block_path),
                                            bbox: pb,
                                            text: None,
                                            points: wpts,
                                            length: seg_len,
                                            area: 0.0,
                                            closed: false,
                                            height: 0.0,
                                            rotation_deg: 0.0,
                                            ..Default::default()
                                        },
                                        clips,
                                    );
                                }
                            }
                        }
                        let p_text_etype = crate::proxy_text_etype(&pf.class_name);
                        for (t_idx, (tx, ty, th, raw_txt)) in pf.texts.iter().enumerate() {
                            let clean = self.decode_ctx.strip_mtext(raw_txt, "");
                            if clean.is_empty()
                                || !tx.is_finite()
                                || !ty.is_finite()
                                || self.proxy_banners.is_proxy_banner(&clean, &pf.class_name)
                            {
                                continue;
                            }
                            let (wx, wy) = mat.apply(*tx, *ty);
                            if !wx.is_finite() || !wy.is_finite() {
                                continue;
                            }
                            let h = (th.abs() * mat.scale_est()).max(0.0);
                            let est_w = crate::estimate_cad_text_width(&clean, h.max(1e-4), 0.85)
                                .max(h * 0.25);
                            let tb = [wx, wy, wx + est_w, wy + h.max(1e-4)];
                            merge_bb(&mut merged_bbox, tb);
                            self.push_entity(
                                SceneEntity {
                                    representation: Representation::ProxyText,
                                    handle,
                                    handle_hex: handle_hex.clone(),
                                    etype: p_text_etype.to_string(),
                                    layer: eff_layer.clone(),
                                    space: space.to_string(),
                                    block_path: Arc::clone(block_path),
                                    sub_id: Some(format!("t{t_idx}")),
                                    bbox: tb,
                                    text: Some(clean),
                                    points: vec![[wx, wy]],
                                    length: 0.0,
                                    area: 0.0,
                                    closed: false,
                                    height: h,
                                    rotation_deg: 0.0,
                                    ..Default::default()
                                },
                                clips,
                            );
                        }
                        if merged_bbox.is_none() {
                            if let Some(((x0, y0), (x1, y1))) = pf.bounds {
                                let is_zero = x0.abs() < 1e-12
                                    && y0.abs() < 1e-12
                                    && x1.abs() < 1e-12
                                    && y1.abs() < 1e-12;
                                if !is_zero {
                                    let corners = [
                                        mat.apply(x0, y0),
                                        mat.apply(x1, y0),
                                        mat.apply(x1, y1),
                                        mat.apply(x0, y1),
                                    ];
                                    let pts: Vec<[f64; 2]> =
                                        corners.into_iter().map(|(x, y)| [x, y]).collect();
                                    if let Some(bb) = bbox_from_points(&pts) {
                                        merge_bb(&mut merged_bbox, bb);
                                        self.push_entity(
                                            SceneEntity {
                                                representation: Representation::ProxyExtent,
                                                handle,
                                                handle_hex,
                                                etype: "ACAD_PROXY_ENTITY".to_string(),
                                                layer: eff_layer,
                                                space: space.to_string(),
                                                block_path: Arc::clone(block_path),
                                                bbox: bb,
                                                text: None,
                                                points: pts,
                                                length: 0.0,
                                                area: 0.0,
                                                closed: false,
                                                height: 0.0,
                                                rotation_deg: 0.0,
                                                ..Default::default()
                                            },
                                            clips,
                                        );
                                    }
                                }
                            }
                        }
                        return merged_bbox;
                    }
                }
                return None;
            }
            _ => {
                let bb = e.bounding_box();
                let is_zero = bb.min.x.abs() < 1e-12
                    && bb.min.y.abs() < 1e-12
                    && bb.max.x.abs() < 1e-12
                    && bb.max.y.abs() < 1e-12;
                let raw = [bb.min.x, bb.min.y, bb.max.x, bb.max.y];
                if !is_zero && raw.iter().all(|v| v.is_finite()) {
                    let corners = [
                        mat.apply(raw[0], raw[1]),
                        mat.apply(raw[2], raw[1]),
                        mat.apply(raw[2], raw[3]),
                        mat.apply(raw[0], raw[3]),
                    ];
                    let pts: Vec<[f64; 2]> = corners.into_iter().map(|(x, y)| [x, y]).collect();
                    if let Some(bbox) = bbox_from_points(&pts) {
                        self.push_entity(
                            SceneEntity {
                                representation: Representation::BoundingBox,
                                handle,
                                handle_hex,
                                etype,
                                layer: eff_layer,
                                space: space.to_string(),
                                block_path: Arc::clone(block_path),
                                bbox,
                                text: None,
                                points: pts,
                                length: 0.0,
                                area: 0.0,
                                closed: false,
                                height: 0.0,
                                rotation_deg: 0.0,
                                ..Default::default()
                            },
                            clips,
                        );
                        return Some(bbox);
                    }
                }
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_planar_polyline(
        &mut self,
        raw: Vec<((f64, f64), f64)>,
        closed: bool,
        normal: acadrust::types::Vector3,
        elevation: f64,
        world: Mat4,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &Arc<[String]>,
        clips: &[ActiveClip],
    ) -> Option<[f64; 4]> {
        raw.first()?;
        // Do not create a closing edge in block-local units. Open paths go
        // through the same world-space noding and gap policy as loose lines.
        let plane = world.mul(&Mat4::from_ocs_arbitrary_axis(normal))
            .mul(&Mat4::translation(0.0, 0.0, elevation));
        let mat = SceneMat2D::projected(plane);
        let (pts, len, area, seg_curvatures) = tessellate_poly_world_with_curvatures(
            &raw,
            closed,
            acadrust::types::Vector3::UNIT_Z,
            &mat,
        );
        let curve_segments = build_poly_curve_segments(&raw, closed, &mat);
        let bbox =
            exact_bulge_poly_bbox_world(&raw, closed, acadrust::types::Vector3::UNIT_Z, &mat)
                .or_else(|| bbox_from_points(&pts))?;
        self.push_entity(
            SceneEntity {
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: Arc::clone(block_path),
                bbox,
                text: None,
                points: pts,
                length: len,
                area,
                closed,
                height: 0.0,
                rotation_deg: 0.0,
                seg_curvatures,
                curve_segments,
                ..Default::default()
            },
            clips,
        );
        Some(bbox)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_text(
        &mut self,
        t: &Text,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &Arc<[String]>,
        mat: &SceneMat2D,
        clips: &[ActiveClip],
    ) -> Option<[f64; 4]> {
        let font = resolve_style_font(self.style_fonts, &t.style);
        let txt = self
            .decode_ctx
            .resolve_entity_field_text(self.doc, t.common.xdictionary_handle, font)
            .filter(|s| s != "####")
            .unwrap_or_else(|| self.decode_ctx.decode_text(&t.value, font).trim().to_string());
        if txt.is_empty() {
            return None;
        }
        let (ox, oy) = crate::text_anchor_ocs(t);
        let (wx, wy) = mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let rot_rad = effective_text_rotation_wcs_rad(mat, t.normal, t.rotation);
        let h = (t.height.abs() * mat.scale_est()).max(0.0);
        let bbox = crate::text_visual_corners_2d(t, &self.decode_ctx)
            .and_then(|corners| {
                let wpts: Vec<[f64; 2]> = corners
                    .into_iter()
                    .map(|(cx, cy)| {
                        let (x, y) = mat.apply(cx, cy);
                        [x, y]
                    })
                    .collect();
                bbox_from_points(&wpts)
            })
            .unwrap_or([wx, wy, wx, wy]);
        self.push_entity(
            SceneEntity {
                representation: Representation::TextAnchor,
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: Arc::clone(block_path),
                bbox,
                text: Some(txt),
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: h,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            clips,
        );
        Some(bbox)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_mtext(
        &mut self,
        m: &MText,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &Arc<[String]>,
        mat: &SceneMat2D,
        clips: &[ActiveClip],
    ) -> Option<[f64; 4]> {
        let font = resolve_style_font(self.style_fonts, &m.style);
        let txt = self
            .decode_ctx
            .resolve_entity_field_text(self.doc, m.common.xdictionary_handle, font)
            .filter(|s| s != "####")
            .unwrap_or_else(|| self.decode_ctx.strip_mtext(&m.value, font));
        if txt.is_empty() {
            return None;
        }
        // DXF spec: MTEXT insertion_point (group codes 10/20/30) is already in WCS (not OCS).
        let (ox, oy) = (m.insertion_point.x, m.insertion_point.y);
        let (wx, wy) = mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let rot_rad = effective_text_rotation_wcs_rad(mat, m.normal, m.rotation);
        let h = (m.height.abs() * mat.scale_est()).max(0.0);
        let _ = AttachmentPoint::MiddleCenter;
        let bbox = crate::mtext_visual_corners_2d(m, &self.decode_ctx)
            .and_then(|corners| {
                let wpts: Vec<[f64; 2]> = corners
                    .into_iter()
                    .map(|(cx, cy)| {
                        let (x, y) = mat.apply(cx, cy);
                        [x, y]
                    })
                    .collect();
                bbox_from_points(&wpts)
            })
            .unwrap_or([wx, wy, wx, wy]);
        self.push_entity(
            SceneEntity {
                representation: Representation::TextAnchor,
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: Arc::clone(block_path),
                bbox,
                text: Some(txt),
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: h,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            clips,
        );
        Some(bbox)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_attrib(
        &mut self,
        att: &AttributeEntity,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &Arc<[String]>,
        mat: &SceneMat2D,
        clips: &[ActiveClip],
    ) -> Option<[f64; 4]> {
        if att.flags.invisible {
            return None;
        }
        let font = resolve_style_font(self.style_fonts, &att.text_style);
        let txt = self.decode_ctx.extract_attrib_text(self.doc, att, font);
        if txt.is_empty() {
            return None;
        }
        let (ox, oy) = crate::geometry_core::attrib_anchor_xy(att);
        let (wx, wy) = mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let rot_rad = effective_text_rotation_wcs_rad(mat, att.normal, att.rotation);
        let h = (att.height.abs() * mat.scale_est()).max(0.0);
        let bbox = crate::attrib_visual_corners_2d(att, &self.decode_ctx)
            .and_then(|corners| {
                let wpts: Vec<[f64; 2]> = corners
                    .into_iter()
                    .map(|(cx, cy)| {
                        let (x, y) = mat.apply(cx, cy);
                        [x, y]
                    })
                    .collect();
                bbox_from_points(&wpts)
            })
            .unwrap_or([wx, wy, wx, wy]);
        self.push_entity(
            SceneEntity {
                representation: Representation::TextAnchor,
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: Arc::clone(block_path),
                bbox,
                text: Some(txt),
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: h,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            clips,
        );
        Some(bbox)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_dimension(
        &mut self,
        dim_ent: &EntityType,
        d: &Dimension,
        handle: u64,
        handle_hex: String,
        etype: String,
        layer: String,
        space: &str,
        block_path: &Arc<[String]>,
        mat: &SceneMat2D,
        clips: &[ActiveClip],
    ) -> Option<[f64; 4]> {
        let base = d.base();
        let eff = crate::effective_dim(self.doc, d, mat.scale_est());
        let txt = eff.shown_text;
        let meas = eff.measured_cad;
        let raw_pts = crate::dimension_bbox_points_2d(self.doc, dim_ent, d);
        let pts: Vec<[f64; 2]> = raw_pts
            .into_iter()
            .map(|(px, py)| {
                let (wx, wy) = mat.apply(px, py);
                [wx, wy]
            })
            .collect();
        let bbox = bbox_from_points(&pts)?;
        if clips.is_empty() || self.passes_clips(clips, bbox) {
            if let Some(sample) = crate::extract_dim_scale_sample(self.doc, d, bbox, mat.scale_est()) {
                self.dim_samples.push(sample);
            }
        }
        let rot_rad = effective_text_rotation_wcs_rad(mat, base.normal, base.text_rotation);
        let xform_pt = |vx: f64, vy: f64| -> Option<[f64; 2]> {
            if !vx.is_finite() || !vy.is_finite() {
                return None;
            }
            let (wx, wy) = mat.apply(vx, vy);
            (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
        };
        let xform_dir = |dx: f64, dy: f64| -> Option<[f64; 2]> {
            let wx = mat.a * dx + mat.b * dy;
            let wy = mat.c * dx + mat.d * dy;
            let len = wx.hypot(wy);
            if len.is_finite() && len > 1e-12 {
                let ux = wx / len;
                let uy = wy / len;
                Some([
                    (ux * 1_000_000.0).round() / 1_000_000.0,
                    (uy * 1_000_000.0).round() / 1_000_000.0,
                ])
            } else {
                None
            }
        };
        let dim_geom = crate::entity_geom::dimension::extract_dimension_geometry(
            self.doc,
            d,
            meas,
            Some(eff.override_raw),
            true,
            xform_pt,
            xform_dir,
        );
        self.push_entity(
            SceneEntity {
                representation: Representation::Dimension,
                handle,
                handle_hex,
                etype,
                layer,
                space: space.to_string(),
                block_path: Arc::clone(block_path),
                bbox,
                text: if txt.is_empty() { None } else { Some(txt) },
                points: pts,
                dimension: Some(Box::new(dim_geom)),
                length: if meas.is_finite() { meas } else { 0.0 },
                area: 0.0,
                closed: false,
                height: 0.0,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            clips,
        );
        Some(bbox)
    }

    fn grid_points(
        &self, ins: &Insert, br: &acadrust::tables::BlockRecord,
    ) -> Option<Vec<acadrust::Vector3>> {
        let total = cad_kernel::minsert_raw_cell_count(ins);
        if total < 64 || br.flags.is_xref || br.flags.is_xref_overlay
            || !ins.attributes.is_empty() || self.xclip.get(ins).is_some()
        {
            return None;
        }
        // Use actual local extrema, never display samples. Do not omit
        // a cell that could contribute a drawing-wide diagnostic.
        let mut points = Vec::new();
        let base_pt = cad_kernel::block_base_point(self.doc, &ins.block_name);
        let first = Mat4::from_insert_cell(ins, base_pt, 0, 0, None);
        for &id in &br.entity_handles {
            let child = self.doc.get_entity(id)?;
            if child.common().xdictionary_handle.is_some() {
                return None;
            }
            match child {
                EntityType::Line(l) => {
                    let d = first.transform_vector(l.end - l.start);
                    let len = d.x.hypot(d.y);
                    if !len.is_finite() || len > crate::MAX_SAFE_COORD * 4. {
                        return None;
                    }
                    points.extend([l.start, l.end]);
                }
                EntityType::Point(p) => points.push(p.location),
                _ => return None,
            }
        }
        Some(points)
    }

    fn query_cells(
        &mut self, ins: &Insert, br: &acadrust::tables::BlockRecord, parent: Mat4, depth: usize,
    ) -> Option<Vec<cad_kernel::InsertCellSe3>> {
        let window = self.window?;
        // Pruning children would shrink an ancestor's reported instance bbox.
        if depth > 0 && (window.instances || depth + 8 >= MAX_BLOCK_DEPTH) {
            return None;
        }
        if let Some(page) = &mut self.page_cells {
            return page.remove(&ins.common.handle);
        }
        let bounds = window.bounds?;
        let total = cad_kernel::minsert_raw_cell_count(ins);
        if total < 64 {
            return None;
        }
        let points = if parent == Mat4::IDENTITY {
            self.grid_points(ins, br)
        } else { None }.or_else(|| array_bounds::points(self, ins, br, parent))?;
        let base_pt = cad_kernel::block_base_point(self.doc, &ins.block_name);
        let mut cells = cad_kernel::expander::placed_window_cells(
            ins, base_pt, &points, bounds, crate::MAX_SAFE_COORD, parent,
        )?;
        // Attached attributes live in the parent's coordinates, and are
        // emitted only by cell (0,0), not translated with every copy.
        if !ins.attributes.is_empty() && cells.first().is_none_or(|c| (c.row,c.col) != (0,0)) {
            cells.insert(0, cad_kernel::InsertCellSe3::new(ins, base_pt, None, 0, 0));
        }
        if (cells.len() as u64) < total {
            window.pruned.set(true);
            crate::cad_trace!("query.array_window","total"=>total,"candidates"=>cells.len(),"depth"=>depth);
        }
        Some(cells)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_insert(
        &mut self,
        ins: &'a Insert,
        parent: Mat4,
        eff_layer: &str,
        space: &str,
        block_path: &Arc<[String]>,
        vp_frozen: Option<&HashSet<String>>,
        clips: &[ActiveClip],
        depth: usize,
        stack: &mut Vec<String>,
    ) -> Option<[f64; 4]> {
        match crate::check_block_expand(depth, &ins.block_name, stack) {
            crate::BlockExpandGuard::Allow => {}
            crate::BlockExpandGuard::DepthExceeded => {
                self.skipped(ins.common.handle.value(), "INSERT", space, "block_depth");
                self.truncated = true;
                self.depth_truncated_count += 1;
                return None;
            }
            crate::BlockExpandGuard::CycleDetected => {
                self.skipped(ins.common.handle.value(), "INSERT", space, "block_cycle");
                self.truncated = true;
                self.cycle_refs_count += 1;
                return None;
            }
            crate::BlockExpandGuard::EmptyName => {
                self.skipped(ins.common.handle.value(), "INSERT", space, "empty_block_name");
                return None;
            }
        }
        let Some(br) = cad_kernel::resolve_insert_block(self.doc, ins) else {
            self.skipped(ins.common.handle.value(), "INSERT", space, "unresolved_block");
            return None;
        };
        let base_pt = cad_kernel::block_base_point(self.doc, &ins.block_name);
        let parent_mat = SceneMat2D::projected(parent);
        let name = ins.block_name.to_ascii_lowercase();
        let matched_xref = self.xrefs.get(&name);
        let selected = if clips.is_empty() && vp_frozen.is_none() {
            self.query_cells(ins, br, parent, depth)
        } else { None };
        let (se3_cells, grid_truncated) = selected.map(|v| (v, false)).unwrap_or_else(||
            cad_kernel::expand_insert_cells_se3(ins, base_pt, None, MAX_MINSERT_DIM));
        self.truncated |= grid_truncated;
        if grid_truncated {
            self.skipped(ins.common.handle.value(), "INSERT", space, "array_limit");
        }
        let referenced_document_id =
            matched_xref.map(|xref| self.document_ids[xref.resolved_path.as_path()]);
        if (br.flags.is_xref || br.flags.is_xref_overlay) && matched_xref.is_none() {
            self.skipped(ins.common.handle.value(), "INSERT", space, "unresolved_xref");
            self.missing_xrefs_count += 1;
            if !self.missing_xref_blocks.contains(&name) {
                self.missing_xref_blocks.push(name.clone());
            }
            let reason = self.xref_failures.and_then(|f| f.reason(&name)).unwrap_or("unknown");
            if let Some(issue) = self.xref_issues.iter_mut().find(|i| {
                i.source_document_id == self.source_document_id && i.block_name == name && i.reason == reason
            }) {
                issue.count += 1;
            } else if let Some(first) = se3_cells.first() {
                let mut path = self.insert_handle_stack.to_vec();
                path.push(first.instance_key(ins));
                self.xref_issues.push(XrefIssue {
                    source_document_id: self.source_document_id,
                    block_name: name.clone(),
                    reason,
                    count: 1,
                    first_insert_handle_path: path,
                });
            }
        }

        let mut attribs_map: BTreeMap<String, String> = BTreeMap::new();
        for att in &ins.attributes {
            let font = resolve_style_font(self.style_fonts, &att.text_style);
            let val = self.decode_ctx.extract_attrib_text(self.doc, att, font);
            let tag = att.tag.trim().to_string();
            if !tag.is_empty() {
                attribs_map.insert(tag, val);
            }
        }
        // Merge legacy pre-R2018 split multiline ATTRIBs (`ACAD_MLATT` / `_001,_002`) via `cad-enablers`.
        if ins.attributes.len() >= 2 {
            for (merged_tag, merged_val) in
                cad_enablers::merge_legacy_multiline_attribs(&ins.attributes, self.doc)
            {
                if !merged_tag.is_empty() && !attribs_map.contains_key(&merged_tag) {
                    let decoded = self.decode_ctx.decode_text(&merged_val, "");
                    attribs_map.insert(merged_tag, decoded);
                }
            }
        }

        let next_path: Arc<[String]> = block_path.iter().cloned()
            .chain(std::iter::once(ins.block_name.clone())).collect();
        let attribs_map = if attribs_map.is_empty() {
            static EMPTY: OnceLock<Arc<BTreeMap<String, String>>> = OnceLock::new();
            Arc::clone(EMPTY.get_or_init(Default::default))
        } else {
            Arc::new(attribs_map)
        };
        stack.push(ins.block_name.clone());

        let mut next_clips = clips.to_vec();
        let local_clip = self.xclip.get(ins);
        let handle = ins.common.handle.value();
        let (block_name, is_dynamic_block) = crate::resolve_effective_block_name_rs(self.doc, ins);
        let definition = Arc::new(InsertFields {
            handle,
            handle_hex: format!("{handle:X}"),
            canonical_block: (is_dynamic_block || block_name != ins.block_name).then(|| block_name.clone()),
            block_name,
            raw_block_name: ins.block_name.clone(),
            is_dynamic_block,
            layer: eff_layer.to_string(),
            space: space.to_string(),
        });
        let mut overall_bb: Option<[f64; 4]> = None;

        // Prebuilt `PreparedSceneXref` caches SortOrderIndex, LayerTable, XClipIndex,
        // style_fonts, ProxyBannerRegistry, and nested children once per unique XREF (#39).
        let child_vp_frozen_owned: Option<HashSet<String>> = matched_xref.and_then(|prep| {
            vp_frozen.map(|vf| {
                let prefix = format!("{}|", prep.xref.block_name.to_ascii_lowercase());
                vf.iter()
                    .filter_map(|s| s.strip_prefix(&prefix).map(str::to_owned))
                    .collect()
            })
        });
        for cell in se3_cells {
            let r = cell.row;
            let c = cell.col;
            let cell_path: Arc<[String]> = self.insert_handle_stack.iter().cloned()
                .chain(std::iter::once(cell.instance_key(ins))).collect();
            let parent_path = std::mem::replace(&mut self.insert_handle_stack, cell_path);
            let child_world = parent.mul(&cell.mat4);
            let sub_mat = SceneMat2D::projected(child_world);
            if let Some(clip) = local_clip {
                next_clips.truncate(clips.len());
                let placed = ActiveClip::new(
                    clip.placed(|x, y| child_world.apply_xy(x, y)), clip.inverted,
                );
                if space == self.native_space {
                    self.model_clips.insert(self.insert_handle_stack.clone(), placed.clone());
                }
                next_clips.push(placed);
            }
            let origin = child_world.transform_point(base_pt);
            let (wx, wy) = (origin.x, origin.y);
            let mut inst_bb: Option<[f64; 4]> = None;

            if let Some(prep) = matched_xref {
                let xref = prep.xref;
                let mut xctx = BuildCtx {
                    window: self.window.filter(|w| !w.instances && w.bounds.is_some()),
                    page_cells: None,
                    native_space: self.native_space,
                    doc: &xref.doc,
                    placements: Default::default(),
                    definitions: self.definitions,
                    source_document_id: self.document_ids[xref.resolved_path.as_path()],
                    document_ids: self.document_ids,
                    surfaces: self.surfaces,
                    decode_ctx: Arc::clone(&xref.decode_ctx),
                    layers: &prep.layers,
                    parent_nonplot: self.parent_nonplot,
                    parent_color: self.parent_color,
                    parent_layer_color: self.parent_layer_color,
                    current_entity_color: self.current_entity_color,
                    xclip: &prep.xclip,
                    model_clips: self.model_clips,
                    sort_index: &prep.sort_index,
                    style_fonts: &prep.style_fonts,
                    xrefs: &prep.children,
                    xref_failures: self.xref_failures.and_then(|f| f.child(&name)),
                    xref_issues: self.xref_issues,
                    proxy_banners: prep.proxy_banners.clone(),
                    anno_active_scale_name: prep.anno_active_scale_name.clone(),
                    entities: Vec::new(),
                    block_instances: Vec::new(),
                    insert_handle_stack: self.insert_handle_stack.clone(),
                    truncated: false,
                    depth_truncated_count: 0,
                    cycle_refs_count: 0,
                    invalid_entities_skipped: 0,
                    missing_xrefs_count: 0,
                    missing_xref_blocks: Vec::new(),
                    spline_errors: Default::default(),
                    projection_errors: Default::default(),
                    dim_samples: Vec::new(),
                };
                if let Some(ref order) = prep.order {
                    let ib = xref.doc.header.model_space_insertion_base;
                    let x_mat = child_world.mul(&Mat4::translation(-ib.x, -ib.y, -ib.z));
                    // The child owns its block namespace. Keep the full insert
                    // path and depth, but compare names only within that document.
                    let mut xstack = Vec::new();
                    for &xeh in order.iter() {
                        if crate::mcp_stdio::request_cancelled() {
                            break;
                        }
                        if let Some(xe) = xref.doc.get_entity(xeh) {
                            xctx.visit_entity(
                                xe,
                                x_mat,
                                Some(eff_layer),
                                space,
                                &next_path,
                                child_vp_frozen_owned.as_ref(),
                                &next_clips,
                                depth + 1,
                                &mut xstack,
                            );
                        } else {
                            xctx.skipped(xeh.value(), "UNKNOWN", space, "missing_block_child");
                        }
                    }
                }
                if xctx.truncated {
                    self.truncated = true;
                }
                self.depth_truncated_count += xctx.depth_truncated_count;
                self.cycle_refs_count += xctx.cycle_refs_count;
                self.invalid_entities_skipped += xctx.invalid_entities_skipped;
                self.missing_xrefs_count += xctx.missing_xrefs_count;
                for bn in xctx.missing_xref_blocks {
                    if !self.missing_xref_blocks.contains(&bn) {
                        self.missing_xref_blocks.push(bn);
                    }
                }
                self.spline_errors.extend(xctx.spline_errors);
                for (reason, count) in xctx.projection_errors {
                    *self.projection_errors.entry(reason).or_default() += count;
                }
                self.dim_samples.extend(xctx.dim_samples);
                self.decode_ctx.merge_telemetry_from(&xctx.decode_ctx);
                self.block_instances.extend(xctx.block_instances);
                for ent in xctx.entities {
                    let ebb = ent.bbox;
                    inst_bb = Some(match inst_bb {
                        Some(cur) => union_box(cur, ebb),
                        None => ebb,
                    });
                    self.entities.push(ent);
                }
            } else {
                for &eh in self.sort_index.handle_view(br.handle, &br.entity_handles).iter() {
                    let Some(child) = self.doc.get_entity(eh) else {
                        self.skipped(eh.value(), "UNKNOWN", space, "missing_block_child");
                        continue;
                    };
                    if let Some(cbb) = self.visit_entity(
                        child,
                        child_world,
                        Some(eff_layer),
                        space,
                        &next_path,
                        vp_frozen,
                        &next_clips,
                        depth + 1,
                        stack,
                    ) {
                        inst_bb = Some(match inst_bb {
                            Some(cur) => union_box(cur, cbb),
                            None => cbb,
                        });
                    }
                }
            }

            // Expand attached ATTRIB entities as text entities too (for top-level / non-grid row 0, col 0)
            if r == 0 && c == 0 {
                for att in &ins.attributes {
                    let att_inherited = att.common.layer.is_empty() || att.common.layer == "0";
                    let a_layer =
                        resolve_effective_layer_at_depth(&att.common.layer, Some(eff_layer), depth + 1);
                    let reason = if att.flags.invisible || att.common.invisible {
                        Some("attribute_hidden")
                    } else if att_inherited {
                        None
                    } else {
                        self.layers.hidden_reason(&a_layer, vp_frozen)
                    };
                    if let Some(reason) = reason {
                        self.skipped(att.common.handle.value(), "ATTRIB", space, reason);
                    } else {
                        let prev_np = self.parent_nonplot;
                        if !att_inherited {
                            self.parent_nonplot = !self.layers.is_plottable(&a_layer);
                        }
                        let prev_ec = self.current_entity_color;
                        let att_layer_color = if att_inherited {
                            self.layers
                                .get(&a_layer)
                                .map(|ls| {
                                    (
                                        ls.aci.clamp(1, 255) as u16,
                                        ls.true_color.map(|(r, g, b)| [r, g, b]),
                                    )
                                })
                                .unwrap_or(self.parent_layer_color)
                        } else {
                            self.layers
                                .get(&a_layer)
                                .map(|ls| {
                                    (
                                        ls.aci.clamp(1, 255) as u16,
                                        ls.true_color.map(|(r, g, b)| [r, g, b]),
                                    )
                                })
                                .unwrap_or((7, None))
                        };
                        self.current_entity_color = match att.common.color {
                            acadrust::Color::Rgb { r, g, b } => (7, Some([r, g, b])),
                            acadrust::Color::ByBlock | acadrust::Color::Index(0) => self.parent_color,
                            acadrust::Color::ByLayer | acadrust::Color::None => att_layer_color,
                            acadrust::Color::Index(idx) => (u16::from(idx), None),
                        };
                        let ah = att.common.handle.value();
                        if let Some(abb) = self.visit_attrib(
                            att,
                            ah,
                            format!("{:X}", ah),
                            "ATTRIB".to_string(),
                            a_layer,
                            space,
                            &next_path,
                            &parent_mat,
                            clips,
                        ) {
                            inst_bb = Some(match inst_bb {
                                Some(cur) => union_box(cur, abb),
                                None => abb,
                            });
                        } else {
                            self.skipped(ah, "ATTRIB", space, "empty_text_or_invalid_anchor");
                        }
                        self.current_entity_color = prev_ec;
                        self.parent_nonplot = prev_np;
                    }
                }
            }

            if !clips.is_empty() && inst_bb.is_none() && !self.point_passes_clips(clips, wx, wy) {
                self.insert_handle_stack = parent_path;
                continue;
            }

            let final_bb = inst_bb.unwrap_or([wx, wy, wx, wy]);
            overall_bb = Some(match overall_bb {
                Some(cur) => union_box(cur, final_bb),
                None => final_bb,
            });

            let sx = sub_mat.a.hypot(sub_mat.c);
            let sy = sub_mat.b.hypot(sub_mat.d);
            let signed_sx = if sub_mat.is_mirrored() { -sx } else { sx };
            self.block_instances.push(BlockInstanceRow {
                source_document_id: self.source_document_id,
                referenced_document_id,
                insert_handle_path: self.insert_handle_stack.clone(),
                definition: Arc::clone(&definition),
                x: wx,
                y: wy,
                scale_x: signed_sx,
                scale_y: sy,
                rotation_deg: sub_mat.rotation_rad().to_degrees(),
                minsert_row: r,
                minsert_col: c,
                bbox: final_bb,
                attribs: attribs_map.clone(),
            });
            self.insert_handle_stack = parent_path;
        }

        stack.pop();
        overall_bb
    }
}

/// NonZero combines overlapping masks as a union only with consistent winding.
fn ccw_ring(points: &[[f64; 2]]) -> std::borrow::Cow<'_, [[f64; 2]]> {
    if contour_signed_area(points) < 0.0 {
        std::borrow::Cow::Owned(points.iter().rev().copied().collect())
    } else {
        std::borrow::Cow::Borrowed(points)
    }
}

/// Callers prepare valid CCW masks once per viewport or WIPEOUT.
fn clip_polygon_shapes_by_contours(
    poly: &[[f64; 2]],
    clips: &[&[[f64; 2]]],
) -> Vec<Vec<Vec<[f64; 2]>>> {
    if poly.len() < 3 || clips.is_empty() {
        return Vec::new();
    }
    ccw_ring(poly).as_ref().overlay_as::<i64>(&clips, OverlayRule::Intersect, FillRule::NonZero)
        .into_iter()
        .filter(|shape| shape.first().is_some_and(|outer| outer.len() >= 3))
        .collect()
}

fn clip_polygon_by_contour(
    poly: &[[f64; 2]],
    clip_contour: &[[f64; 2]],
) -> Vec<Vec<[f64; 2]>> {
    if clip_contour.len() < 3 {
        return Vec::new();
    }
    clip_polygon_shapes_by_contours(poly, &[&ccw_ring(clip_contour)])
        .into_iter().flatten().filter(|ring| ring.len() >= 3).collect()
}

fn clip_open_polyline_by_contours(
    pts: &[[f64; 2]],
    clips: &[&[[f64; 2]]],
) -> Vec<Vec<[f64; 2]>> {
    if pts.len() < 2 || clips.is_empty() {
        return Vec::new();
    }
    let rule = ClipRule { invert: false, boundary_included: true };
    pts.clip_by_as::<i64>(&clips, FillRule::NonZero, rule)
        .into_iter()
        .filter(|chain| chain.len() >= 2)
        .collect()
}

fn clip_open_polyline_by_contour(
    pts: &[[f64; 2]],
    clip_contour: &[[f64; 2]],
) -> Vec<Vec<[f64; 2]>> {
    if clip_contour.len() < 3 {
        return Vec::new();
    }
    clip_open_polyline_by_contours(pts, &[&ccw_ring(clip_contour)])
}

/// Retain one slot per visible source. Stage only split fragments before
/// that slot, then merge backwards without copying the viewport suffix.
fn compact_viewport_rows(
    rows: &mut Vec<SceneEntity>,
    start: usize,
    mut keep: impl FnMut(&mut SceneEntity, &mut Vec<SceneEntity>) -> bool,
) {
    let mut extra = Vec::new();
    let mut positions = Vec::new();
    let mut retained = start;
    rows.extract_if(start.., |row| {
        let before = extra.len();
        if !keep(row, &mut extra) {
            debug_assert_eq!(before, extra.len());
            return true;
        }
        positions.extend((before..extra.len()).map(|i| retained + i));
        retained += 1;
        false
    }).for_each(drop);
    if extra.is_empty() { return; }
    rows.resize_with(retained + extra.len(), SceneEntity::default);
    let mut dest = rows.len();
    for (pos, entity) in positions.into_iter().zip(extra).rev() {
        while dest > pos + 1 {
            dest -= 1;
            retained -= 1;
            rows.swap(dest, retained);
        }
        dest -= 1;
        rows[dest] = entity;
    }
}

/// The clipped chains own their vertices. Only additional fragments need
/// another copy of the instance metadata and shared native source.
fn append_viewport_fragments(
    output: &mut Vec<SceneEntity>,
    mut entity: SceneEntity,
    fragments: impl Iterator<Item = (Vec<[f64; 2]>, f64, f64)>,
) {
    entity.points = Vec::new();
    entity.hatch_paths = None;
    entity.spline_map = None;
    entity.seg_curvatures = Vec::new();
    entity.projected_arc = None;
    entity.curve_segments = None;
    let mut fragments = fragments.filter_map(|(points, length, area)| {
        let bbox = bbox_from_points(&points)?;
        Some((points, length, area, bbox))
    }).peekable();
    while let Some((points, length, area, bbox)) = fragments.next() {
        if fragments.peek().is_none() {
            output.push(SceneEntity { points, length, area, bbox, ..entity });
            break;
        }
        output.push(SceneEntity { points, length, area, bbox, ..entity.clone() });
    }
}

/// Fast early-exit `i64` spatial predicate: returns true iff polygon `outer` completely covers `inner`
/// (powered by `i_overlay 9.3::FloatRelate::covers_as::<i64>`).
pub fn polygon_covers_i64(outer: &[[f64; 2]], inner: &[[f64; 2]]) -> bool {
    if outer.len() < 3 || inner.len() < 3 {
        return false;
    }
    outer.covers_as::<i64>(&inner)
}

/// Fast early-exit `i64` spatial predicate: returns true iff two polygons share any point
/// (powered by `i_overlay 9.3::FloatRelate::intersects_as::<i64>`).
pub fn polygons_intersect_i64(a: &[[f64; 2]], b: &[[f64; 2]]) -> bool {
    if a.len() < 3 || b.len() < 3 {
        return false;
    }
    a.intersects_as::<i64>(&b)
}

/// Batch union/simplification of multiple polygons via `i_overlay 9.3`'s recommended
/// `SimplifyShape::simplify_shape_as::<i64>` (official FAQ #2).
pub(crate) fn union_polygons_i64(polys: &[Vec<[f64; 2]>]) -> Vec<Vec<Vec<[f64; 2]>>> {
    if polys.is_empty() {
        return Vec::new();
    }
    polys.simplify_shape_as::<i64>(FillRule::NonZero)
}

fn stitch_collinear_scene_text_tokens(entities: &mut Vec<SceneEntity>) {
    // A handle alone cannot identify the owner of a synthetic token: another
    // XREF or another placement can supply exactly the same handle and glyphs.
    type Scope<'a> = (usize, &'a str, &'a [String]);
    let mut text_heights: Vec<f64> = entities
        .iter()
        .filter(|e| e.text.is_some())
        .map(|e| {
            if e.height.is_finite() && e.height.abs() > 1e-12 {
                e.height.abs()
            } else {
                (e.bbox[3] - e.bbox[1]).abs()
            }
        })
        .filter(|&h| h.is_finite() && h > 1e-12)
        .collect();
    text_heights.sort_by(|a, b| a.total_cmp(b));
    let dedup_cell = text_heights
        .get(text_heights.len() / 2)
        .copied()
        .map(|h| (h * 0.25).max(1e-12))
        .unwrap_or(1e-9);
    let mut groups: BTreeMap<Scope<'_>, (Vec<usize>, Vec<crate::TextItem>)> = BTreeMap::new();
    let mut existing = HashSet::new();
    for (index, ent) in entities.iter().enumerate() {
        let Some(ref txt) = ent.text else {
            continue;
        };
        let t = txt.trim();
        if t.is_empty() {
            continue;
        }
        let cx = 0.5 * (ent.bbox[0] + ent.bbox[2]);
        let cy = 0.5 * (ent.bbox[1] + ent.bbox[3]);
        let scope = (ent.source_document_id, ent.space.as_str(), ent.insert_handle_path.as_ref());
        existing.insert((
            scope,
            (cx / dedup_cell).round() as i64,
            (cy / dedup_cell).round() as i64,
            t,
        ));
        if crate::is_stitchable_text_etype(&ent.etype) && crate::is_single_numeric_token_char(t) {
            let h = if ent.height.is_finite() && ent.height.abs() > 1e-12 {
                ent.height.abs()
            } else {
                (ent.bbox[3] - ent.bbox[1])
                    .abs()
                    .max((ent.bbox[2] - ent.bbox[0]).abs())
                    .max(1e-12)
            };
            let ax = ent.points.first().map(|p| p[0]).unwrap_or(cx);
            let ay = ent.points.first().map(|p| p[1]).unwrap_or(cy);
            let (indices, text_items) = groups.entry(scope).or_default();
            indices.push(index);
            text_items.push(crate::TextItem {
                x: ax,
                y: ay,
                cx,
                cy,
                text: t.to_string(),
                etype: ent.etype.clone(),
                layer: ent.layer.clone(),
                aci: if ent.aci == 0 { 7 } else { ent.aci },
                rgb: ent.rgb,
                height: h,
                handle: Some(ent.handle_hex.clone()),
                visual_bbox: Some(ent.bbox),
            });
        }
    }

    let mut derived = Vec::new();
    for (scope, (indices, items)) in groups {
        if items.len() < 3 {
            continue;
        }
        crate::collect_stitched_with(&items, |st, chain| {
            let key = (
                scope,
                (st.cx / dedup_cell).round() as i64,
                (st.cy / dedup_cell).round() as i64,
                st.text.as_str(),
            );
            if existing.contains(&key) {
                return;
            }
            let src = &entities[indices[chain[0]]];
            let contributors = chain.iter().map(|&k| {
                let e = &entities[indices[k]];
                TextContributor {
                    handle_hex: e.handle_hex.clone(),
                    etype: e.etype.clone(),
                    sub_id: e.sub_id.clone(),
                }
            }).collect();
            let h = st.height.abs().max(1e-12);
            let half_w = 0.5 * crate::estimate_cad_text_width(&st.text, h, 0.85).max(h * 0.5);
            let bbox = [st.cx - half_w, st.cy - h * 0.5, st.cx + half_w, st.cy + h * 0.5];
            derived.push(SceneEntity {
                source_document_id: src.source_document_id,
                insert_handle_path: src.insert_handle_path.clone(),
                handle: 0,
                handle_hex: "0".into(),
                contributors: Some(Box::new(contributors)),
                etype: "STITCHED_TOKEN".to_string(),
                layer: st.layer,
                aci: src.aci,
                rgb: src.rgb,
                space: src.space.clone(),
                block_path: src.block_path.clone(),
                bbox,
                text: Some(st.text),
                points: vec![[st.cx, st.cy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: h,
                rotation_deg: 0.0,
                ..Default::default()
            });
        });
    }
    entities.extend(derived);
}

/// Build a [`NormalizedScene`] directly from an in-memory `CadDocument` with full options.
pub fn build_normalized_scene_with_opts(
    doc: &CadDocument,
    parent_path: Option<&Path>,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
) -> Result<NormalizedScene, String> {
    let xrefs = match parent_path {
        Some(p) if !p.as_os_str().is_empty() => crate::fidelity_ext::resolve_xrefs_rs(
            doc, p, crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
        ),
        _ => Vec::new(),
    };
    build_scene_with_references(doc, parent_path, layout_arg, auto_rotate, shx_dirs, &xrefs)
}

fn build_scene_with_references(
    doc: &CadDocument,
    parent_path: Option<&Path>,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
    resolved_xrefs: &[crate::fidelity_ext::ResolvedXref],
) -> Result<NormalizedScene, String> {
    build_scene_with_diagnostics(doc, parent_path, layout_arg, auto_rotate, shx_dirs, resolved_xrefs, None, None)
}

fn ordered_xref_documents(
    refs: &[crate::fidelity_ext::ResolvedXref],
) -> BTreeMap<&Path, &Arc<CadDocument>> {
    fn collect<'a>(
        refs: &'a [crate::fidelity_ext::ResolvedXref],
        docs: &mut BTreeMap<&'a Path, &'a Arc<CadDocument>>,
    ) {
        for xr in refs {
            docs.insert(xr.resolved_path.as_path(), &xr.doc);
            collect(&xr.children, docs);
        }
    }
    let mut docs = BTreeMap::new();
    collect(refs, &mut docs);
    docs
}

#[allow(clippy::too_many_arguments)]
fn build_scene_with_diagnostics(
    doc: &CadDocument,
    parent_path: Option<&Path>,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
    resolved_xrefs: &[crate::fidelity_ext::ResolvedXref],
    xref_failures: Option<&crate::fidelity_ext::XrefFailures>,
    window: Option<&QueryWindow>,
) -> Result<NormalizedScene, String> {
    let _building = crate::memory_budget::reserve("scene", doc.entities().count().saturating_mul(1024))?;
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, parent_path);
    let canonical_layer_states = crate::build_layer_states(doc);
    let mut layers = LayerTable::from_layer_states(&canonical_layer_states);
    let xclip = build_xclip_index(doc);
    let missing_shx_fonts = if shx_dirs.is_empty() {
        crate::shx_font::find_missing_shx_fonts_with_registry(doc, &decode_ctx.shx_registry)
    } else {
        let mut all_dirs: Vec<PathBuf> = shx_dirs.to_vec();
        if let Some(ref d) = decode_ctx.doc_dir {
            all_dirs.push(d.clone());
        }
        collect_missing_shx_fonts(doc, &all_dirs)
    };
    let style_fonts = build_style_font_map(doc);
    // Delegate layout auto-resolution to the single canonical `crate::resolve_active_layout`
    // so inspect / search / crop / query / loops / stats / annotate always pick the exact same layout.
    let (raw_layout, br_h, ents, _summaries) =
        crate::resolve_active_layout(doc, layout_arg, &canonical_layer_states)?;
    let sort_index = crate::rich_ir::SortOrderIndex::build(doc);

    let units = resolve_space_units(doc, &raw_layout);

    let is_model = raw_layout.eq_ignore_ascii_case("Model");
    let ucs_deg = if auto_rotate && is_model {
        crate::detect_ucs_deg(doc, &raw_layout, &ents, &canonical_layer_states)
    } else {
        0.0
    };
    let base_mat = if ucs_deg.abs() > 1.0 {
        let rad = -ucs_deg.to_radians();
        let (cr, sr) = (rad.cos(), rad.sin());
        SceneMat2D {
            a: cr,
            b: -sr,
            c: sr,
            d: cr,
            tx: 0.0,
            ty: 0.0,
        }
    } else {
        SceneMat2D::identity()
    };

    let prepared_xrefs = PreparedSceneXref::build_map(&canonical_layer_states, resolved_xrefs);
    PreparedSceneXref::merge_canonical_layer_names(&prepared_xrefs, &mut layers.canonical_names);

    // Assign IDs before walking the layout. Sorting canonical paths makes the
    // numbering independent of hash order, pagination and INSERT traversal.
    // Keep paths in this temporary index only, never in public entity rows.
    let documents = ordered_xref_documents(resolved_xrefs);
    let window = window.filter(|_| is_model && array_bounds::independent(doc)
        && documents.values().all(|xref| array_bounds::independent(xref)));
    let document_ids: BTreeMap<_, _> = documents
        .into_keys().enumerate().map(|(index, path)| (path, index + 1)).collect();
    let mut surfaces = crate::rich_ir::explode_bridge::SurfaceCache::new();
    let mut definitions = spatial::Definitions::default();
    let mut model_clips = BTreeMap::new();
    let mut xref_issues = Vec::new();
    let mut ctx = BuildCtx {
        page_cells: None,
        window,
        native_space: &raw_layout,
        doc,
        model_clips: &mut model_clips,
        placements: Default::default(),
        definitions: &mut definitions,
        source_document_id: 0,
        document_ids: &document_ids,
        surfaces: &mut surfaces,
        decode_ctx: Arc::clone(&decode_ctx),
        layers: &layers,
        parent_nonplot: false,
        parent_color: (7, None),
        parent_layer_color: (7, None),
        current_entity_color: (7, None),
        xclip: &xclip,
        sort_index: &sort_index,
        style_fonts: &style_fonts,
        xrefs: &prepared_xrefs,
        xref_failures,
        xref_issues: &mut xref_issues,
        proxy_banners: crate::cad_protocol::ProxyBannerRegistry::from_doc(doc),
        anno_active_scale_name: cad_enablers::document_annotation_scale(doc).name,
        entities: Vec::with_capacity(ents.len()),
        block_instances: Vec::new(),
        insert_handle_stack: Arc::default(),
        truncated: false,
        depth_truncated_count: 0,
        cycle_refs_count: 0,
        invalid_entities_skipped: 0,
        missing_xrefs_count: 0,
        missing_xref_blocks: Vec::new(),
        spline_errors: Default::default(),
        projection_errors: Default::default(),
        dim_samples: Vec::new(),
    };

    let mut space_scales: HashMap<String, f64> = HashMap::new();
    let mut viewport_rows = Vec::new();
    let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 1);
    let root_path = Arc::default();

    let ordered_ents = sort_index.entity_view(br_h, ents.into());
    if base_mat.is_identity() {
        if let Some((w, page)) = ctx.window.and_then(|w| Some((w, w.page?))) {
            if let Some((selection, total)) = array_page::plan(&ctx, &ordered_ents, page)? {
                ctx.page_cells = Some(selection);
                w.total.set(Some(total));
                w.pruned.set(true);
            }
        }
    }
    for &e in ordered_ents.iter() {
        crate::cache_version::check_cancelled()?;
        if !is_model {
            if let EntityType::Viewport(vp) = e {
                if is_renderable_ps_viewport(vp) {
                    let vp_frozen = build_vp_frozen_set(doc, vp);
                    let vp_mat = viewport_placement(vp);
                    let vp_scale = if vp.view_height.abs() > 1e-9 {
                        (vp.height / vp.view_height).abs()
                    } else {
                        1.0
                    };
                    let vp_space = format!("{raw_layout}:VP{}", vp.id);
                    space_scales.insert(vp_space.clone(), vp_scale);
                    if let Some(ms_br) = doc.block_records.get("*Model_Space") {
                        let vp_clip_poly = extract_vp_clip_polygon_paper(doc, vp);
                        let vp_clip = vp_clip_poly.as_deref().map(|p| ActiveClip::from_slice(p, false));
                        let rect_box = [
                            vp.center.x - 0.5 * vp.width,
                            vp.center.y - 0.5 * vp.height,
                            vp.center.x + 0.5 * vp.width,
                            vp.center.y + 0.5 * vp.height,
                        ];
                        let vp_box = match vp_clip_poly.as_deref().and_then(bbox_from_points) {
                            Some(pb) => [
                                rect_box[0].max(pb[0]),
                                rect_box[1].max(pb[1]),
                                rect_box[2].min(pb[2]),
                                rect_box[3].min(pb[3]),
                            ],
                            None => rect_box,
                        };
                        let before_len = ctx.entities.len();
                        let before_blk_len = ctx.block_instances.len();
                        let before_dim_len = ctx.dim_samples.len();
                        let ordered_ms_handles =
                            sort_index.handle_view(ms_br.handle, &ms_br.entity_handles);
                        for &mh in ordered_ms_handles.iter() {
                            crate::cache_version::check_cancelled()?;
                            if let Some(me) = doc.get_entity(mh) {
                                ctx.visit_entity(
                                    me,
                                    vp_mat,
                                    None,
                                    &vp_space,
                                    &root_path,
                                    Some(&vp_frozen),
                                    &[],
                                    0,
                                    &mut stack,
                                );
                            }
                        }
                        // Apply the SAME viewport clipping operator C_vp uniformly to entities,
                        // block_instances (BOM), and dim_samples (local scale calibration), and
                        // restore model units via Jacobian (1 / vp_scale, 1 / vp_scale^2).
                        let inv_vp_scale = if vp_scale.is_finite() && vp_scale > 1e-12 {
                            1.0 / vp_scale
                        } else {
                            1.0
                        };
                        let inv_vp_scale2 = inv_vp_scale * inv_vp_scale;
                        let rescale_vp_entity = |ent: &mut SceneEntity| {
                            if ent.etype != "DIMENSION" {
                                ent.length *= inv_vp_scale;
                            }
                            ent.area *= inv_vp_scale2;
                        };
                        // Only filter the suffix emitted by this viewport. Earlier views
                        // have already been clipped in their own paper coordinates.
                        let visible = |bbox| bbox_passes_vp_clip(bbox, vp_box, vp_clip.as_ref());
                        ctx.block_instances.extract_if(before_blk_len.., |blk| {
                            if !visible(blk.bbox) {
                                return true;
                            }
                            blk.bbox = [
                                blk.bbox[0].max(vp_box[0]),
                                blk.bbox[1].max(vp_box[1]),
                                blk.bbox[2].min(vp_box[2]),
                                blk.bbox[3].min(vp_box[3]),
                            ];
                            false
                        }).for_each(drop);
                        ctx.dim_samples.extract_if(before_dim_len.., |sample| !visible(sample.bbox))
                            .for_each(drop);
                        let vp_rect_contour: [[f64; 2]; 4] = [
                            [vp_box[0], vp_box[1]],
                            [vp_box[2], vp_box[1]],
                            [vp_box[2], vp_box[3]],
                            [vp_box[0], vp_box[3]],
                        ];
                        // Preserve ALL connected fragments of concave VPCLIP ∩ vp_rect (never drop fragments via max_by)
                        let mut effective_vp_clips = match vp_clip_poly.as_deref() {
                            Some(poly) if poly.len() >= 3 => {
                                let intersected = clip_polygon_by_contour(poly, &vp_rect_contour);
                                if intersected.is_empty() {
                                    vec![poly.to_vec()]
                                } else {
                                    intersected
                                }
                            }
                            _ => vec![vp_rect_contour.to_vec()],
                        };
                        for ring in &mut effective_vp_clips {
                            if contour_signed_area(ring) < 0.0 {
                                ring.reverse();
                            }
                        }
                        let masks: Vec<_> = effective_vp_clips.iter().map(Vec::as_slice).collect();
                        let inside = |ent: &SceneEntity| vp_clip.is_none()
                            && ent.bbox[0] >= vp_box[0] && ent.bbox[1] >= vp_box[1]
                            && ent.bbox[2] <= vp_box[2] && ent.bbox[3] <= vp_box[3];
                        compact_viewport_rows(&mut ctx.entities, before_len, |ent, extra| {
                            if !visible(ent.bbox) { return false; }
                            if inside(ent) || ent.points.is_empty() {
                                rescale_vp_entity(ent);
                                return true;
                            }
                            let before = extra.len();
                            if ent.points.len() == 1 {
                                let p = ent.points[0];
                                let pt_ok = p[0] >= vp_box[0]
                                    && p[0] <= vp_box[2]
                                    && p[1] >= vp_box[1]
                                    && p[1] <= vp_box[3]
                                    && vp_clip.as_ref().is_none_or(|clip| clip.passes(p[0], p[1]));
                                if pt_ok { rescale_vp_entity(ent); }
                                return pt_ok;
                            } else if let Some(paths) = ent.hatch_paths.as_deref() {
                                let filled = ent.filled_rings(paths);
                                if filled.is_empty() { return false; }
                                let shapes = filled.overlay_as::<i64>(
                                    &masks, OverlayRule::Intersect, FillRule::NonZero);
                                if shapes.is_empty() { return false; }
                                ent.area = shapes_net_area_local(&shapes) * inv_vp_scale2;
                                let rings: Vec<_> = shapes.into_iter().flatten().collect();
                                ent.length = rings.iter().map(|r| polyline_perimeter(r, true))
                                    .sum::<f64>() * inv_vp_scale;
                                let (points, paths) = pack_hatch(rings, acadrust::entities::HatchStyleType::Normal);
                                let Some(bounds) = bbox_from_points(&points) else { return false };
                                ent.points = points;
                                ent.hatch_paths = Some(paths);
                                ent.bbox = bounds;
                                return true;
                            } else if ent.closed && ent.points.len() >= 3 {
                                let shapes = clip_polygon_shapes_by_contours(&ent.points, &masks);
                                let fragments = shapes.into_iter().map(|shape| {
                                    let perimeter: f64 = shape.iter().map(|c| polyline_perimeter(c, true)).sum();
                                    let mut rings = shape.into_iter();
                                    let outer = rings.next().expect("validated outer ring");
                                    let holes: f64 = rings.map(|h| contour_signed_area(&h).abs()).sum();
                                    let area = (contour_signed_area(&outer).abs() - holes).max(0.0);
                                    (outer, perimeter * inv_vp_scale, area * inv_vp_scale2)
                                });
                                append_viewport_fragments(extra, std::mem::take(ent), fragments);
                            } else {
                                let paths = clip_open_polyline_by_contours(&ent.points, &masks);
                                let fragments = paths.into_iter().map(|path| {
                                    let length = polyline_perimeter(&path, false) * inv_vp_scale;
                                    (path, length, 0.0)
                                });
                                append_viewport_fragments(extra, std::mem::take(ent), fragments);
                            }
                            if extra.len() == before { return false; }
                            *ent = extra.pop().expect("nonempty fragment batch");
                            true
                        });
                        if before_len < ctx.entities.len() {
                            viewport_rows.push(ViewportRows {
                                rows: before_len..ctx.entities.len(),
                                handle: vp.common.handle.value(),
                                scale: vp_scale,
                            });
                        }
                    }
                    // Emit the active PaperSpace VIEWPORT window frame (matching `rich_ir/normalize.rs`:
                    // turning off a viewport's layer hides only the plotted border, NOT the active viewport
                    // window itself, so `query --type VIEWPORT` and `extents_bbox == union(query)` align).
                    let h = vp.common.handle.value();
                    let rect_box = [
                        vp.center.x - 0.5 * vp.width,
                        vp.center.y - 0.5 * vp.height,
                        vp.center.x + 0.5 * vp.width,
                        vp.center.y + 0.5 * vp.height,
                    ];
                    let (vp_aci, vp_rgb) = match vp.common.color {
                        acadrust::Color::Rgb { r, g, b } => (7, Some([r, g, b])),
                        acadrust::Color::ByLayer | acadrust::Color::None => ctx
                            .layers
                            .get(&vp.common.layer)
                            .map(|ls| {
                                (
                                    ls.aci.clamp(1, 255) as u16,
                                    ls.true_color.map(|(r, g, b)| [r, g, b]),
                                )
                            })
                            .unwrap_or((7, None)),
                        acadrust::Color::Index(idx) if idx > 0 => (u16::from(idx), None),
                        _ => (7, None),
                    };
                    ctx.entities.push(SceneEntity {
                        handle: h,
                        handle_hex: format!("{h:X}"),
                        etype: "VIEWPORT".to_string(),
                        layer: vp.common.layer.clone(),
                        aci: vp_aci,
                        rgb: vp_rgb,
                        space: raw_layout.clone(),
                        block_path: Arc::default(),
                        bbox: rect_box,
                        text: None,
                        points: vec![
                            [rect_box[0], rect_box[1]],
                            [rect_box[2], rect_box[1]],
                            [rect_box[2], rect_box[3]],
                            [rect_box[0], rect_box[3]],
                        ],
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    });
                }
                continue;
            }
        }
        ctx.visit_entity(
            e,
            base_mat.embedded(),
            None,
            &raw_layout,
            &root_path,
            None,
            &[],
            0,
            &mut stack,
        );
    }

    crate::cache_version::check_cancelled()?;
    let mut entities = ctx.entities;
    stitch_collinear_scene_text_tokens(&mut entities);
    let occluded_entities_count = apply_wipeout_occlusion(&mut entities);
    let block_instances = ctx.block_instances;
    let truncated = ctx.truncated;
    let depth_truncated_count = ctx.depth_truncated_count;
    let cycle_refs_count = ctx.cycle_refs_count;
    let invalid_entities_skipped = ctx.invalid_entities_skipped;
    let missing_xrefs_count = ctx.missing_xrefs_count;
    let missing_xref_blocks = ctx.missing_xref_blocks;
    let spline_errors = ctx.spline_errors.into_iter().map(str::to_owned).collect();
    let projection_errors = ctx.projection_errors.into_iter()
        .map(|(reason, count)| format!("{reason}({count})")).collect();
    let dim_samples = ctx.dim_samples;
    // All retained definitions now belong to the emitted rows.
    drop(definitions);
    let global_dim_ratios: Vec<f64> = dim_samples.iter().map(|s| s.dimlfac).collect();
    let calibrated_scale = crate::compute_calibrated_scale_from_ratios(&global_dim_ratios);

    let entity_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = entities
        .iter()
        .enumerate()
        .map(|(idx, ent)| {
            GeomWithData::new(
                Rectangle::from_corners([ent.bbox[0], ent.bbox[1]], [ent.bbox[2], ent.bbox[3]]),
                idx,
            )
        })
        .collect();
    let entity_rtree = Arc::new(RTree::bulk_load(entity_items));

    let block_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = block_instances
        .iter()
        .enumerate()
        .map(|(idx, blk)| {
            GeomWithData::new(
                Rectangle::from_corners([blk.bbox[0], blk.bbox[1]], [blk.bbox[2], blk.bbox[3]]),
                idx,
            )
        })
        .collect();
    let block_rtree = RTree::bulk_load(block_items);

    let text_items: Vec<GeomWithData<[f64; 2], usize>> = entities
        .iter()
        .enumerate()
        .filter_map(|(idx, ent)| {
            let t = ent.text.as_ref()?;
            if t.trim().is_empty() {
                return None;
            }
            let cx = 0.5 * (ent.bbox[0] + ent.bbox[2]);
            let cy = 0.5 * (ent.bbox[1] + ent.bbox[3]);
            Some(GeomWithData::new([cx, cy], idx))
        })
        .collect();
    let text_rtree = RTree::bulk_load(text_items);

    Ok(NormalizedScene {
        path: String::new(),
        snapshot_version: None,
        doc_reasons: Vec::new(),
        active_layout: decode_ctx.decode_text(&raw_layout, ""),
        ucs_deg,
        units,
        layers,
        missing_shx_fonts,
        entities,
        block_instances,
        model_clips,
        entity_rtree,
        block_rtree,
        text_rtree,
        space_scales,
        viewport_rows,
        truncated,
        depth_truncated_count,
        cycle_refs_count,
        invalid_entities_skipped,
        missing_xrefs_count,
        missing_xref_blocks,
        xref_issues,
        spline_errors,
        projection_errors,
        occluded_entities_count,
        calibrated_scale,
        dim_samples,
        query_enrich: None,
        cached_all_loops: OnceLock::new(),
        cached_layer_loops: OnceLock::new(),
        cached_canonical: OnceLock::new(),
        unavailable_canonical: OnceLock::new(),
        loops_init_lock: Mutex::new(()),
        canonical_init_lock: Mutex::new(()),
        _mem_lease: crate::memory_budget::Lease::zero(),
    })
}

/// Build a [`NormalizedScene`] directly from an in-memory `CadDocument` (`auto_rotate = true`).
pub fn build_normalized_scene(
    doc: &CadDocument,
    layout_arg: &str,
    shx_dirs: &[PathBuf],
) -> Result<NormalizedScene, String> {
    build_normalized_scene_with_opts(doc, None, layout_arg, true, shx_dirs)
}




pub mod length;
pub mod line_faces;
pub mod mixed_faces;
mod curve_check;
mod loop_measure;
mod overlay_error;
use overlay_error::OverlayError;
mod overlay_groups;
mod overlay_budget;
use overlay_budget::OverlayBudget;
mod arc_overlap;
mod radial;
mod curve_nodes;
mod spline_nodes;
mod polygonize;
mod stitch;
use stitch::stitch_open_segments_for_space;

mod area_engine;
mod paperspace_measure;
pub use area_engine::*;
pub use paperspace_measure::*;

#[cfg(test)]
mod area_trace;
#[cfg(test)]
mod layer_probe;
#[cfg(test)]
mod tests;
