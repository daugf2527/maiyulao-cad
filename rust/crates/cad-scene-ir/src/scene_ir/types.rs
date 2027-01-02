//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
use super::*;

mod hatch_perimeter;
pub use hatch_perimeter::HatchPerimeter;
pub(super) use hatch_perimeter::hatch_perimeter;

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
pub(super) struct HatchMetric {
    pub(super) indices: Box<[usize]>,
    pub(super) sampled: f64,
    pub(super) method: &'static str,
    pub(super) fallback: Option<&'static str>,
    pub(super) xy: SceneMat2D,
}

pub(super) fn measure_hatch(
    h: &acadrust::entities::Hatch,
    plane: &Mat4,
    overlay_buf: &mut Option<FloatOverlay<[f64; 2], i64>>,
) -> (Vec<[f64; 2]>, Box<HatchPaths>, Box<crate::entity_geom::hatch::HatchGeometry>, f64) {
    use kurbo::Shape;
    use std::cell::Cell;
    let mut indices = Vec::new();
    let refined_steps = |angle: f64, n: usize| refined_arc_steps(angle).max(n);
    let extra = Cell::new(0usize);
    let rings = crate::project_hatch_loops(&h.paths, plane, usize::MAX, |angle, n| {
        extra.set(extra.get().saturating_add(refined_steps(angle, n) - n));
        n
    }, |i| indices.push(i));
    let sampled = compute_hatch_area_by_style_with_buf(&rings, h.style, overlay_buf);
    let mut hatch_geom = Box::new(crate::entity_geom::hatch::extract_hatch_geometry(
        h, plane, &rings, &indices,
    ));
    let xy = SceneMat2D::projected(*plane);
    for lp in &mut hatch_geom.boundary_loops {
        if let Some(path) = h.paths.get(lp.index) {
            lp.curve = hatch_perimeter::loop_curve(path, &xy);
        }
    }
    let (points, mut paths) = pack_hatch(rings, h.style);
    // Kurbo's Arc::area covers a full ellipse, irrespective of sweep.
    let whole = match h.paths.as_slice() {
        [path] if path.edges.len() == 1 && indices.len() == 1 =>
            crate::hatch_arc(&path.edges[0]).filter(|arc| arc.sweep_angle.abs() == TAU),
        _ => None,
    };
    let (area, method, fallback) = if let Some(arc) = whole {
        (arc.area() * xy.det().abs(), "kurbo_full_conic", None)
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
            (overlay_components_with_buf(owned, h.style, overlay_buf).0, "i_overlay_i64_refined_conics", None)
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

/// Steps of an arc spanning `angle` radians when the area of a HATCH is refined: twice the
/// full-turn density that keeps the chord deficit within `AREA_REL_ERROR`, since the small
/// segments left after subtracting chords need the finer resolution.
fn refined_arc_steps(angle: f64) -> usize {
    (angle / TAU * (2 * overlay_steps(1.)) as f64).ceil() as usize
}

/// Most points the refined rings of one HATCH's loops may hold, as when refining its area.
pub const MAX_HATCH_CURVE_POINTS: usize = MAX_OVERLAY_CONIC_POINTS;

/// The ring of a loop rebuilt from its `HatchBoundaryLoop::curve`, with each arc sampled as
/// finely as `measure_hatch` samples it to refine the row's `area`, so a Boolean operation on
/// the loops measures that area instead of the display chords in `points`. Edges join as the
/// fill joins them: an end that is not where the next edge starts gets its own point.
///
/// `budget` is what the loops of the HATCH may still add; `None` once a loop would pass it,
/// or for an edge without points, an arc sweeping more than a full turn, or a non-finite point.
pub fn hatch_curve_ring(
    curve: &[crate::entity_geom::hatch::HatchLoopEdge],
    budget: &mut usize,
) -> Option<Vec<[f64; 2]>> {
    use crate::entity_geom::hatch::HatchLoopEdge;
    let mut ring: Vec<[f64; 2]> = Vec::new();
    for (i, edge) in curve.iter().enumerate() {
        let next = curve[(i + 1) % curve.len()].start();
        let end = match edge {
            HatchLoopEdge::Lines { points } => {
                let (&last, body) = points.split_last()?;
                *budget = budget.checked_sub(points.len())?;
                ring.extend_from_slice(body);
                last
            }
            HatchLoopEdge::Arc { center, u, v, start_angle, sweep, start, end } => {
                // A slack of a few ulps keeps a full turn whose angles were rounded.
                if !(sweep.is_finite() && sweep.abs() <= TAU * (1. + 1e-12)) {
                    return None;
                }
                let n = refined_arc_steps(sweep.abs()).max(4);
                *budget = budget.checked_sub(n + 1)?;
                let arc = crate::transform::ProjectedArc {
                    center: (center[0], center[1]),
                    u: (u[0], u[1]),
                    v: (v[0], v[1]),
                    start: *start_angle,
                    sweep: *sweep,
                };
                ring.push(*start);
                if shallow::use_chord(*sweep) {
                    let chord = shallow::ChordArc::new(arc, [*start, *end]);
                    ring.extend((1..n).map(|k| chord.sample(k as f64 / n as f64)));
                } else {
                    ring.extend((1..n).map(|k| {
                        <[f64; 2]>::from(arc.point(arc.start + arc.sweep * k as f64 / n as f64))
                    }));
                }
                *end
            }
        };
        if next != Some(end) {
            ring.push(end);
        }
    }
    (ring.len() >= 3 && ring.iter().flatten().all(|c| c.is_finite())).then_some(ring)
}

/// Exclusive ends of projected rings in the shared point buffer.
#[derive(Debug, Clone, Serialize)]
pub struct HatchPaths {
    pub ends: Box<[usize]>,
    #[serde(serialize_with = "serialize_hatch_style")]
    pub style: acadrust::entities::HatchStyleType,
    #[serde(skip)]
    pub(super) metric: Option<HatchMetric>,
    /// Boundary length of a HATCH, or why it is not known. `None` for a REGION face.
    #[serde(skip)]
    pub(super) perimeter: Option<Result<HatchPerimeter, &'static str>>,
    /// One entry per ring of a REGION face, empty for a hatch.
    #[serde(skip)]
    pub(super) traits: Box<[region_area::RingTraits]>,
}

impl HatchPaths {
    /// What an owned row without points keeps: the perimeter, but no rings.
    pub(super) fn perimeter_only(&self) -> Option<Box<Self>> {
        self.perimeter.is_some().then(|| Box::new(Self {
            ends: Box::default(),
            style: self.style,
            metric: None,
            perimeter: self.perimeter,
            traits: Box::default(),
        }))
    }
}

/// One loop of a hatch inside the joined points of its row.
#[derive(Debug, Clone, Serialize)]
pub struct HatchLoopRange {
    /// Path number in the HATCH. In a row cut by a viewport, the position among its loops.
    pub index: usize,
    pub role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_index: Option<usize>,
    pub start: usize,
    pub count: usize,
}

pub use cad_kernel::entity_geom::leader::{
    MultiLeaderArrowhead, MultiLeaderGeometry, MultiLeaderRootGeometry,
};

pub(super) fn serialize_hatch_style<S: serde::Serializer>(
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

pub(super) fn pack_hatch(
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
    (points, Box::new(HatchPaths { ends, style, metric: None, perimeter: None, traits: Box::default() }))
}

#[derive(Debug, Clone, Default)]
pub struct SceneEntity {
    /// Which scene adapter produced the row when native geometry is unavailable.
    pub representation: Representation,
    /// Snapshot-local document identity. Host = 0, resolved XREFs = 1..N.
    pub source_document_id: usize,
    /// The source of a marked PDF fragment, separate from its current CAD identity.
    pub pdf_origin: Option<Box<cad_kernel::origin::PaintOrigin>>,
    pub handle: u64,
    pub handle_hex: String,
    pub etype: String,
    pub layer: String,
    pub aci: u16,
    pub rgb: Option<[u8; 3]>,
    /// Resolved physical lineweight in millimeters (`None` when Default/unspecified).
    pub lineweight_mm: Option<f64>,
    /// Effective CAD linetype name (resolved through ByLayer; `None` when Continuous/unspecified).
    pub linetype: Option<Arc<str>>,
    /// True when this entity originated on layer `"0"` and inherited its parent `INSERT` layer.
    /// Not serialized.
    pub inherited_parent_layer: bool,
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
    /// On-demand raw unstripped text preserved only for `TOLERANCE` entities and formatted
    /// `MTEXT` / `ProxyText` containing control codes (`{\`, `\S`, `%%`, `^J`) that differ from
    /// display `text`. `None` for ordinary entities; not serialized.
    pub raw_text: Option<Box<str>>,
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
    /// The projected up vector of a text row lies to the right of its reported baseline
    /// (`rotation_deg`). Set on native TEXT/MTEXT/ATTRIB/ATTDEF, decoded custom and proxy
    /// text, TOLERANCE frames, TABLE cells, MULTILEADER rows with text and STITCHED_TOKEN
    /// rows. Rows that report a fixed 0 degree baseline (TABLE cells, MULTILEADER,
    /// STITCHED_TOKEN) are judged against that baseline, and an upright dimension label
    /// against its baseline after the turn. MTEXT, TABLE and MULTILEADER extrusions are not
    /// folded in yet (#1865). Internal layout information only. The reported height remains
    /// unsigned.
    pub text_frame_mirrored: bool,
    /// True when this text row was recovered from a decoded custom/proprietary object rather
    /// than authored as a native text entity. Query type widening keys off this provenance flag
    /// instead of treating every text anchor (notably ATTDEF templates) as physical TEXT.
    pub custom_decoded_text: bool,
    /// True when this entity lies strictly behind a higher-draw-order `WIPEOUT` mask (`V6-16`).
    pub occluded_by_wipeout: bool,
    /// True when this entity originates from a non-plottable layer in its owning document / host
    /// `XREF|LAYER` override (preserving nonplot exclusions across attached XREFs).
    pub nonplot_in_source: bool,
    /// True on the wire rows of a REGION whose area could not be computed. Not serialized.
    pub area_omitted: bool,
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
    pub(super) fn source_class(&self) -> Option<cad_kernel::quantity::Class> {
        self.pdf_origin.as_ref().map(|o| cad_kernel::quantity::classify(o.kind).painted())
    }

    pub(super) fn area_candidate(&self) -> bool {
        cad_kernel::quantity::classify(&self.etype).area_candidate(self.source_class())
    }

    pub fn hatch_rings(&self) -> impl Iterator<Item = &[[f64; 2]]> {
        self.hatch_paths.iter().flat_map(|p| p.ends.iter()).scan(0, |start, &end| {
            let ring = self.points.get(*start..end)?;
            *start = end;
            Some(ring)
        })
    }

    /// Boundary length of a HATCH, or why it is not known. `None` for any other entity.
    pub fn perimeter(&self) -> Option<Result<HatchPerimeter, &'static str>> {
        self.hatch_paths.as_deref()?.perimeter
    }

    pub(super) fn scale_perimeter(&mut self, s: f64) {
        if let Some(Ok(p)) = self.hatch_paths.as_deref_mut().and_then(|paths| paths.perimeter.as_mut()) {
            p.outer *= s;
            p.holes *= s;
            p.total *= s;
        }
    }

    /// The loops of a HATCH in `points`, `None` for any other entity.
    ///
    /// Read from `hatch.boundary_loops`, the one description of the loops, so `loops` and the
    /// input of `booleanPolygons()` never disagree. A viewport clip replaces those loops with
    /// the cut rings (see `derived_boundary_loops`), whose `index` is the ring position.
    pub fn hatch_loops(&self) -> Option<Vec<HatchLoopRange>> {
        let (paths, hatch) = (self.hatch_paths.as_deref()?, self.hatch.as_deref()?);
        // Measured loops follow the rings in order; loops of cut rings name their ring.
        let in_ring_order = paths.metric.is_some();
        Some(hatch.boundary_loops.iter().enumerate().filter_map(|(i, l)| {
            let ring = if in_ring_order { i } else { l.index };
            let end = *paths.ends.get(ring)?;
            let start = ring.checked_sub(1).map_or(0, |previous| paths.ends[previous]);
            Some(HatchLoopRange {
                index: l.index,
                role: l.role,
                parent_index: l.parent_index,
                start,
                count: end - start,
            })
        }).collect())
    }

    pub(super) fn filled_rings(&self, paths: &HatchPaths) -> Vec<Vec<[f64; 2]>> {
        hatch_fill_paths(self.hatch_rings().filter(|r| r.len() >= 3)
            .map(std::borrow::Cow::Borrowed).collect(), paths.style)
    }

    /// Box center of an entity that carries non-blank text.
    pub(super) fn text_center(&self) -> Option<[f64; 2]> {
        let text = self.text.as_ref()?;
        (!text.trim().is_empty()).then(|| {
            [
                0.5 * (self.bbox[0] + self.bbox[2]),
                0.5 * (self.bbox[1] + self.bbox[3]),
            ]
        })
    }

    /// Placement anchor of a text-bearing row in scene coordinates: the already-transformed
    /// MULTILEADER content anchor when there is one, else the first point. The first point of a
    /// MULTILEADER is its leader tip, not where the text sits, so query paging, inspect.texts
    /// and text listings must all go through this to keep one order (#1182).
    pub fn text_anchor(&self) -> Option<[f64; 2]> {
        self.multileader
            .as_deref()
            .and_then(|m| m.content_at)
            .or_else(|| self.points.first().copied())
    }

    // A clamped spline can return to its start without a DXF closure flag.
    // Keep the reader flag and length unchanged. Only area consumers use this view.
    pub(super) fn closed_for_area(&self) -> bool {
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
    pub(super) include_points: bool,
    pub(super) include_raw_text: bool,
    pub(super) viewport_ref: Option<(usize, u128)>,
    pub(super) layer_hidden: bool,
    pub(super) layer_frozen: bool,
    pub(super) own: Option<OwnProperties<'a>>,
}

impl Serialize for SceneEntity {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        QueryEntity {
            entity: self,
            include_points: true,
            include_raw_text: false,
            viewport_ref: None,
            layer_hidden: false,
            layer_frozen: false,
            own: None,
        }
        .serialize(serializer)
    }
}

impl Serialize for QueryEntity<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename = "SceneEntity")]
        struct Fields<'a> {
            source_document_id: usize,
            #[serde(skip_serializing_if = "Option::is_none")]
            pdf_origin: Option<&'a cad_kernel::origin::PaintOrigin>,
            handle: u64,
            handle_hex: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            source_ref: Option<String>,
            etype: &'a str,
            layer: &'a str,
            aci: u16,
            #[serde(skip_serializing_if = "Option::is_none")]
            rgb: Option<[u8; 3]>,
            #[serde(skip_serializing_if = "Option::is_none")]
            own: Option<OwnProperties<'a>>,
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
            #[serde(skip_serializing_if = "Option::is_none")]
            raw_text: Option<&'a str>,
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
            #[serde(skip_serializing_if = "Option::is_none")]
            perimeter: Option<Option<HatchPerimeter>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            perimeter_unavailable_reason: Option<&'static str>,
            closed: bool,
            #[serde(default)]
            height: f64,
            rotation_deg: f64,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            occluded_by_wipeout: bool,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            layer_hidden: bool,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            layer_frozen: bool,
        }
        let Self {
            entity: e,
            include_points,
            include_raw_text,
            viewport_ref,
            layer_hidden,
            layer_frozen,
            own,
        } = *self;
        Fields {
            source_document_id: e.source_document_id,
            pdf_origin: e.pdf_origin.as_deref(),
            handle: e.handle,
            handle_hex: &e.handle_hex,
            source_ref: viewport_ref.map(|(row, hash)| source::viewport_key(e.handle, row, hash)),
            etype: &e.etype,
            layer: &e.layer,
            aci: cad_kernel::reported_aci(if e.aci == 0 { 7 } else { e.aci }, e.rgb),
            rgb: e.rgb,
            own,
            space: &e.space,
            block_path: &e.block_path,
            insert_handle_path: &e.insert_handle_path,
            sub_id: e.sub_id.as_deref(),
            contributors: e.contributors.as_ref().map(|v| v.as_slice()),
            bbox: e.bbox,
            text: e.text.as_deref(),
            raw_text: include_raw_text.then_some(e.raw_text.as_deref()).flatten(),
            points: if include_points { &e.points } else { &[] },
            // An owned row without points keeps a perimeter there, but no rings.
            hatch_paths: e.hatch_paths.as_deref().filter(|p| include_points && !p.ends.is_empty()),
            hatch: if include_points { e.hatch.as_deref() } else { None },
            multileader: if include_points { e.multileader.as_deref() } else { None },
            dimension: if include_points { e.dimension.as_deref() } else { None },
            polyline_width: e.spatial.as_ref().and_then(spatial::SpatialSource::polyline_width_summary),
            length: e.length,
            area: e.area,
            perimeter: e.perimeter().map(Result::ok),
            perimeter_unavailable_reason: e.perimeter().and_then(Result::err),
            closed: e.closed,
            height: e.height,
            rotation_deg: e.rotation_deg,
            occluded_by_wipeout: e.occluded_by_wipeout,
            layer_hidden,
            layer_frozen,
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
    pub(super) definition: Arc<InsertFields>,
    pub x: f64,
    pub y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation_deg: f64,
    pub minsert_row: u16,
    pub minsert_col: u16,
    pub bbox: [f64; 4],
    /// Tag to value; a repeated tag keeps its first ATTRIB ([`cad_kernel::fold_insert_attribs`]).
    /// The complete list, when a tag repeats, is [`InsertFields::attrib_entries`].
    pub attribs: Arc<BTreeMap<String, String>>,
}

fn attrib_entries_is_empty(entries: &Arc<[cad_kernel::AttribEntry]>) -> bool {
    entries.is_empty()
}

impl BlockInstanceRow {
    /// True when this INSERT repeats an ATTRIB tag, so `attribs` cannot hold every value.
    pub fn has_duplicate_attrib_tags(&self) -> bool {
        !self.definition.attrib_entries.is_empty()
    }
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
    /// Every ATTRIB in order with its handle, present only when a tag repeats in this INSERT
    /// (#1360). It belongs to the INSERT, so every array cell shares it here instead of each
    /// row carrying its own pointer: rows are budgeted per cell and repeated tags are rare.
    #[serde(skip_serializing_if = "attrib_entries_is_empty")]
    pub attrib_entries: Arc<[cad_kernel::AttribEntry]>,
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
    pub fn whole(row: usize, chord: usize) -> Self {
        Self { chord: [row, chord], interval: [0., 1.] }
    }

    pub fn portion(self, t0: f64, t1: f64) -> Self {
        let [a, b] = self.interval;
        let at = |t| if t == 1.0 { b } else { a + (b - a) * t };
        Self { interval: [at(t0), at(t1)], ..self }
    }

    pub(super) fn oriented(mut self, reverse: bool) -> Self {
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
    pub(super) spline_partition: Option<usize>,
    #[serde(skip)]
    pub(super) support: Option<Box<crate::transform::ProjectedArc>>,
    /// Combined over all coincident contours of the row.
    #[serde(skip)]
    pub(super) faces: region_area::RingFaces,
    #[serde(skip)]
    pub(super) basis: loop_measure::Basis,
    #[cfg(any(test, feature = "test-probes"))]
    #[serde(skip)]
    pub area_inputs: Vec<(usize, usize)>,
    pub contours: Vec<usize>,
    /// (edge starting vertex, source oriented along the face walk).
    pub edges: Vec<(usize, EdgeSource)>,
    /// Contributors of deduplicated contours, without claiming vertex alignment.
    pub duplicates: Vec<usize>,
    #[serde(skip)]
    pub(super) cluster: Option<Box<ClusterEvidence>>,
    #[serde(skip)]
    pub(super) touching_hole: Option<Box<TouchingHole>>,
}

/// A dual-graph decision before nesting and boolean overlay, not a final deduction.
#[derive(Debug, Clone)]
pub(super) struct TouchingHole {
    pub(super) depth: usize,
    pub(super) sample: Option<EdgeSource>,
    pub(super) from_duplicate: bool,
}

/// Count face edges once even when several coincident contributors moved.
/// Keep just one affected source chord, never an arbitrary coincident source.
#[derive(Debug, Clone, Default)]
pub(super) struct ClusterEvidence {
    pub(super) movement: loop_measure::ChordMovement,
    pub(super) moved_edges: usize,
    pub(super) duplicate_moved_edges: usize,
    pub(super) sample: Option<[usize; 2]>,
}

impl LoopOrigins {
    pub(super) fn merge_duplicate_evidence(&mut self, other: &mut Self) {
        self.faces.merge(&other.faces);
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

    pub(super) fn source_ref(scene: &NormalizedScene, row: usize) -> Option<String> {
        let e = scene.entities.get(row).filter(|e| e.handle != 0)?;
        if let Some((index, hash)) = source::viewport_ref(scene, row) {
            return Some(source::viewport_key(e.handle, index, hash));
        }
        scene.doc_id()
            .filter(|_| !scene.space_scales.contains_key(&e.space))
            .map(|version| source::key(version, scene, e))
    }

    pub(super) fn chord_sample(scene: &NormalizedScene, [row, chord]: [usize; 2]) -> Option<serde_json::Value> {
        let e = scene.entities.get(row).filter(|e| e.handle != 0)?;
        let mut sample = source::identity(e);
        sample["chord"] = chord.into();
        if let Some(key) = Self::source_ref(scene, row) {
            sample["source_ref"] = key.into();
        }
        Some(sample)
    }

    pub(super) fn hole_detail(&self, scene: &NormalizedScene) -> Option<Box<serde_json::Value>> {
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

    pub(super) fn cluster_detail(&self, scene: &NormalizedScene) -> Option<Box<serde_json::Value>> {
        let evidence = self.cluster.as_ref()?;
        let sample = evidence.sample.and_then(|chord| Self::chord_sample(scene, chord));
        Some(Box::new(serde_json::json!({
            "moved_edges": evidence.moved_edges,
            "duplicate_moved_edges": evidence.duplicate_moved_edges,
            "sample": sample,
        })))
    }
}

pub fn loop_evidence_counts(rows: &[ClosedLoopRow]) -> (usize, usize) {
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drawing_properties: Option<DrawingProperties>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drawing_properties: Option<DrawingProperties>,
    pub instances: Vec<Row>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Vec<crate::block_defs::BlockDefinitionOut>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_blocks: Option<Vec<cad_plugin_api::DynamicBlockInstanceInfo>>,
}

/// Native PaperSpace geometry metrics (sheet border, title block, paper annotations — NEVER mixed with viewports).
#[derive(Debug, Clone, Serialize)]
pub struct PaperNativeMeasure {
    #[serde(skip)]
    pub net_before_rounding: Option<f64>,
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
    pub paper_layer_lengths: HashMap<String, f64>,
    #[serde(skip)]
    pub paper_clip_handles: HashSet<u64>,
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
    pub(super) before_output_rounding: Option<f64>,
    pub(super) absolute_output_rounding: Option<f64>,
    pub(super) bound_unavailable_reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) same_depth_union: Option<OverlayError>,
}

impl NetAreaError {
    pub fn new(raw: Option<f64>, reported: Option<f64>, certainty: AreaCertainty) -> Self {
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

    pub fn with_union(mut self, stats: OverlayError, scale: f64) -> Self {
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_area_scope: Option<String>,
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
    pub overlay_error: OverlayError,
    pub clip_area: Option<Result<source::ClipArea, &'static str>>,
    #[cfg(any(test, feature = "test-probes"))]
    pub traces: Vec<area_trace::Space>,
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
    /// Empty summary used when a fast Web request intentionally skips closed-loop polygonization.
    pub fn empty_skipped() -> Self {
        Self {
            overlay_error: OverlayError::default(),
            clip_area: None,
            #[cfg(any(test, feature = "test-probes"))]
            traces: Vec::new(),
            rows: Vec::new(),
            total_net_area: None,
            total_gross_area: None,
            total_net_area_lower_bound: None,
            total_gross_area_lower_bound: None,
            area_certainty: AreaCertainty::Unavailable,
            hatch_area: 0.0,
            total_net_area_m2: None,
            overlay_shapes_count: 0,
            open_segments_processed: 0,
            stitched_open_cycles: 0,
            by_layer_net_area: HashMap::new(),
            by_layer_certainty: HashMap::new(),
            loops_incomplete: true,
            degraded: true,
            degraded_reasons: vec!["closed_loops_skipped_fast".to_owned()],
            partial_reasons: vec!["closed_loops_skipped_fast".to_owned()],
            loop_work_used: None,
            loop_work_limit: None,
            loop_elapsed_ms: None,
            excluded_nonplot_layers: Vec::new(),
            gap_tol_applied: None,
            gap_snapped_count: 0,
        }
    }

    pub(super) fn retained_bytes(&self) -> usize {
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

    pub(super) fn unavailable(reason: String) -> Self {
        Self {
            #[cfg(any(test, feature = "test-probes"))]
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

pub(super) struct LeasedAllLoops {
    pub(super) loops: CachedAllLoops,
    pub(super) _lease: crate::memory_budget::Lease,
}

pub(super) struct LeasedCanonical {
    pub(super) view: cad_kernel::CanonicalScene,
    pub(super) _lease: crate::memory_budget::Lease,
}

// Ranges cover the projected rows only, excluding the paper frame.
pub(super) struct ViewportRows {
    pub(super) masks: Vec<Vec<[f64; 2]>>,
    pub(super) rectangular: bool,
    pub(super) model_to_paper: [f64; 16],
    pub(super) rows: std::ops::Range<usize>,
    pub(super) handle: u64,
    pub(super) scale: f64,
}

#[derive(Clone, serde::Serialize)]
pub(super) struct XrefIssue {
    pub(super) source_document_id: usize,
    pub(super) block_name: String,
    pub(super) reason: &'static str,
    // Count INSERT visits like missing_xrefs_count, not MINSERT cells.
    pub(super) count: usize,
    pub(super) first_insert_handle_path: Vec<String>,
}

/// Lightweight spatial index entry for a visible `OLE2FRAME` entity (without copying
/// binary OLE compound-file payload into the scene IR).
#[derive(Debug, Clone)]
pub struct OleFrameRef {
    pub source_document_id: usize,
    pub handle: u64,
    pub handle_hex: String,
    pub layer: String,
    pub space: String,
    pub insert_handle_path: Arc<[String]>,
    pub bbox: [f64; 4],
    pub source_application: Option<String>,
}

/// Pure format-level diagnostic metadata collected once during scene construction
/// (domain-agnostic, zero-lexicon).
#[derive(Debug, Clone, Default)]
pub struct DocDiagnosticMeta {
    pub code_page: Option<String>,
    pub is_legacy_r14: bool,
    pub custom_classes: Vec<String>,
    pub underlay_paths: Vec<String>,
    pub r14_high_byte_suspicion: bool,
}

impl DocDiagnosticMeta {
    pub fn from_doc(doc: &CadDocument, ents: &[&EntityType]) -> Self {
        Self::from_doc_iter(doc, ents.iter().copied())
    }

    /// Lightweight metadata scan requiring zero scene/block expansion (used by fast `render` envelope).
    pub fn from_doc_raw(doc: &CadDocument) -> Self {
        Self::from_doc_iter(doc, doc.entities())
    }

    fn from_doc_iter<'a>(doc: &'a CadDocument, ents: impl Iterator<Item = &'a EntityType>) -> Self {
        let code_page = {
            let cp = doc.header.code_page.trim();
            (!cp.is_empty()).then(|| cp.to_string())
        };
        let is_legacy_r14 = matches!(
            doc.version,
            acadrust::DxfVersion::AC1009
                | acadrust::DxfVersion::AC1012
                | acadrust::DxfVersion::AC1014
        );
        let mut custom_classes: Vec<String> = Vec::new();
        for cls in doc.classes.iter() {
            let name = cls.dxf_name.trim();
            if !name.is_empty() && !custom_classes.iter().any(|existing| existing == name) {
                custom_classes.push(name.to_string());
            }
        }
        let mut underlay_paths: Vec<String> = Vec::new();
        for obj in doc.objects.values() {
            if let ObjectType::UnderlayDefinition(def) = obj {
                let raw = def.file_path.trim();
                if !raw.is_empty() && !underlay_paths.iter().any(|existing| existing == raw) {
                    underlay_paths.push(raw.to_string());
                }
            }
        }
        underlay_paths.sort();

        let is_legacy_cp = is_legacy_r14
            || code_page.as_deref().is_some_and(|cp| {
                let up = cp.to_ascii_uppercase();
                up.contains("1252") || up.contains("8859")
            });
        let r14_high_byte_suspicion = if is_legacy_cp {
            let mut hits = 0usize;
            for ent in ents.take(2000) {
                let raw_txt: Option<&str> = match ent {
                    EntityType::Text(t) => Some(t.value.as_str()),
                    EntityType::MText(m) => Some(m.value.as_str()),
                    _ => None,
                };
                if let Some(s) = raw_txt {
                    if s.chars().any(|c| ('\u{0080}'..='\u{00FF}').contains(&c))
                        && !s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
                    {
                        hits += 1;
                        if hits >= 2 {
                            break;
                        }
                    }
                }
            }
            hits >= 2
        } else {
            false
        };

        Self {
            code_page,
            is_legacy_r14,
            custom_classes,
            underlay_paths,
            r14_high_byte_suspicion,
        }
    }
}

pub struct NormalizedScene {
    pub path: String,
    // Bound to the loaded drawing and its tracked XREFs before publishing the scene.
    pub(super) doc_id: Option<Box<str>>,
    pub(super) doc_reasons: Vec<String>,
    pub active_layout: String,
    /// Identity of the selected block record, independent of the decoded tab name.
    pub is_model_space: bool,
    pub ucs_deg: f64,
    pub units: DrawingUnits,
    pub layers: LayerTable,
    pub missing_shx_fonts: Vec<String>,
    pub entities: Vec<SceneEntity>,
    pub block_instances: Vec<BlockInstanceRow>,
    /// Lightweight spatial index of visible `OLE2FRAME` entities (zero binary payload copy).
    pub ole_frames: Vec<OleFrameRef>,
    /// Format-level diagnostic metadata collected once during scene construction.
    pub doc_meta: DocDiagnosticMeta,
    // Only placed model clips. Descendants reuse their ancestors via INSERT path prefixes.
    pub(super) model_clips: BTreeMap<Arc<[String]>, ActiveClip>,
    pub entity_rtree: cad_kernel::canonical_scene::EntityIndex,
    pub block_rtree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    pub(super) text_rtree: OnceLock<RTree<GeomWithData<[f64; 2], usize>>>,
    /// Linear scale factor `paper_units / model_units` for each `space` (default `1.0`).
    /// For a 1:100 PaperSpace viewport, `space_scales["Layout1:VP2"] = 0.01`, so real-world
    /// length is `paper_len / scale` and real-world area is `paper_area / (scale * scale)`.
    pub space_scales: HashMap<String, f64>,
    pub(super) viewport_rows: Vec<ViewportRows>,
    pub truncated: bool,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub invalid_entities_skipped: usize,
    /// Subset of `invalid_entities_skipped` already flagged by `entity_has_invalid_coords`, so
    /// loader-probed scenes do not double-report them as both `invalid_coordinates` and
    /// `skipped_scene_inputs`.
    pub invalid_coords_skipped: usize,
    pub missing_xrefs_count: usize,
    pub missing_xref_blocks: Vec<String>,
    pub unresolved_blocks: cad_kernel::expander::UnresolvedBlocks,
    pub(super) view_inputs: model_vp_cache::ViewInputGates,
    pub(super) xref_issues: Vec<XrefIssue>,
    pub occluded_entities_count: usize,
    pub include_hidden_layers: bool,
    pub hidden_layer_entity_count: usize,
    pub hidden_by_layer: BTreeMap<String, usize>,
    pub calibrated_scale: Option<crate::CalibratedScale>,
    pub pdf_scale_provenance: Option<crate::CalibratedScale>,
    pub spline_errors: Vec<String>,
    pub(super) omitted_regions: region_area::OmittedRegions,
    pub(super) unknown_underlay_extents: usize,
    // Other wire projections contribute length but never enter the planar loop solver.
    pub projection_errors: Vec<String>,
    /// Host-only dimension samples in world coordinates for `m_per_cad` resolution.
    pub dim_samples: Vec<crate::DimScaleSample>,
    pub(super) query_enrich: Option<Arc<OnceLock<Arc<dyn std::any::Any + Send + Sync>>>>,
    pub(super) cached_all_loops: OnceLock<LeasedAllLoops>,
    pub(super) cached_layer_loops: OnceLock<LeasedAllLoops>,
    pub(super) cached_canonical: OnceLock<LeasedCanonical>,
    pub(super) unavailable_canonical: OnceLock<Box<cad_kernel::CanonicalScene>>,
    pub(super) loops_init_lock: Mutex<()>,
    pub(super) canonical_init_lock: Mutex<()>,
    pub(super) _mem_lease: crate::memory_budget::Lease,
}

impl NormalizedScene {
    /// Centers of the non-blank texts, with their `entities` index. Built on the first use.
    pub fn text_rtree(&self) -> &RTree<GeomWithData<[f64; 2], usize>> {
        self.text_rtree.get_or_init(|| {
            let centers = self.entities.iter().enumerate().filter_map(|(idx, ent)| {
                Some(GeomWithData::new(ent.text_center()?, idx))
            });
            RTree::bulk_load(centers.collect())
        })
    }

    /// Counts rejected scene entities not already covered by the loader's `invalid_coordinates`
    /// probe, so a single NaN/Inf entity is never double-reported as both `invalid_coordinates`
    /// and `skipped_scene_inputs`.
    pub(super) fn skipped_inputs_reason(&self) -> Option<String> {
        let has_doc_invalid = self
            .doc_reasons
            .iter()
            .any(|r| r.starts_with("invalid_coordinates("));
        let count = if has_doc_invalid {
            self.invalid_entities_skipped
                .saturating_sub(self.invalid_coords_skipped)
        } else {
            self.invalid_entities_skipped
        };
        (count > 0).then(|| crate::DegradedReasonKind::SkippedSceneInputs.format_with_count(count))
    }

    /// Canonical list of scene degradation reasons (MINSERT/entity truncation, block depth/cycle
    /// limits, missing/cyclic XREFs, spline/projection errors, underlays of unknown size, plot unit
    /// errors, and document probe reasons), deduplicated in deterministic order.
    pub fn degraded_reasons(&self) -> Vec<String> {
        let mut reasons = self.placement_reasons();
        reasons.extend(self.omitted_regions.reason());
        reasons
    }

    /// [`Self::degraded_reasons`] of a request that reads no areas.
    pub(super) fn placement_reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        let mut push_unique = |reason: String| {
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        };
        if let Some(reason) = self.skipped_inputs_reason() {
            push_unique(reason);
        }
        for r in &self.spline_errors {
            push_unique(r.clone());
        }
        for r in &self.projection_errors {
            push_unique(r.clone());
        }
        if let Some(r) = leaf_visit::unknown_extents_reason(self.unknown_underlay_extents) {
            push_unique(r);
        }
        if let Some(r) = self.unresolved_block_refs_reason() {
            push_unique(r);
        }
        if self.missing_xrefs_count > 0 {
            push_unique(
                crate::DegradedReasonKind::MissingXrefs.format_with_count(self.missing_xrefs_count),
            );
        }
        let xref_cycle_count = self.xref_cycle_count();
        if xref_cycle_count > 0 {
            push_unique(
                crate::DegradedReasonKind::XrefCycleTruncated.format_with_count(xref_cycle_count),
            );
        }
        for r in self.traversal_limit_reasons() {
            push_unique(r);
        }
        if let Some(ref r) = self.units.units_unavailable_reason {
            if r.starts_with("invalid_plot_paper_units") {
                push_unique(r.clone());
            }
        }
        for r in &self.doc_reasons {
            push_unique(r.clone());
        }
        reasons
    }

    /// Why some host INSERT placements of this scene were never expanded, so any count of
    /// `block_instances` is a lower bound: unresolved block references, block depth and cycle
    /// limits, and the MINSERT cap or entity budget (`scene_entity_limit_truncated`). Unlike
    /// the crate-private `placement_reasons` it leaves out geometry, XREF, plot-unit and document probe
    /// reasons, which never drop a host placement.
    pub fn placement_expansion_reasons(&self) -> Vec<String> {
        self.unresolved_block_refs_reason()
            .into_iter()
            .chain(self.traversal_limit_reasons())
            .collect()
    }

    /// `unresolved_block_refs(n)` when some INSERT names a block the document does not define.
    /// Shared by [`Self::placement_reasons`] and [`Self::placement_expansion_reasons`].
    fn unresolved_block_refs_reason(&self) -> Option<String> {
        (self.unresolved_blocks.count > 0).then(|| {
            crate::DegradedReasonKind::UnresolvedBlockRefs
                .format_with_count(self.unresolved_blocks.count)
        })
    }

    /// Block traversal limits, in report order: depth truncation, block cycles, and the MINSERT
    /// cap or entity budget when neither of those caused the truncation. Shared by
    /// [`Self::placement_reasons`] and [`Self::placement_expansion_reasons`].
    fn traversal_limit_reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.depth_truncated_count > 0 {
            reasons.push(
                crate::DegradedReasonKind::SceneTruncated
                    .format_with_count(self.depth_truncated_count),
            );
        }
        if self.cycle_refs_count > 0 {
            reasons.push(format!("block_cycle_refs({})", self.cycle_refs_count));
        }
        if self.truncated && self.cycle_refs_count == 0 && self.depth_truncated_count == 0 {
            reasons.push("scene_entity_limit_truncated".to_string());
        }
        reasons
    }

    /// Reasons the geometry of the canonical view carries: splines and projections that failed,
    /// underlays of unknown size and regions without an area.
    fn geometry_reasons(&self) -> Vec<String> {
        self.spline_errors
            .iter()
            .chain(&self.projection_errors)
            .cloned()
            .chain(leaf_visit::unknown_extents_reason(self.unknown_underlay_extents))
            .chain(self.skipped_inputs_reason())
            .chain(self.omitted_regions.reason())
            .collect()
    }

    pub fn quantity_degradations(&self) -> Vec<String> {
        let mut reasons = collect_scene_input_degradations(self);
        reasons.extend_from_slice(&self.projection_errors);
        self.append_doc_reasons(&mut reasons);
        reasons
    }

    pub fn append_doc_reasons(&self, reasons: &mut Vec<String>) {
        for reason in &self.doc_reasons {
            if !reasons.contains(reason) {
                reasons.push(reason.clone());
            }
        }
    }

    pub fn xref_cycle_count(&self) -> usize {
        self.xref_issues
            .iter()
            .filter(|i| i.reason == "cycle")
            .map(|i| i.count)
            .sum()
    }

    /// Non-building typed read of the lazily materialized query enrichment payload.
    /// Returns `None` until a caller explicitly initializes it.
    pub fn query_enrich_any<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.query_enrich
            .as_ref()
            .and_then(|cell| cell.get())
            .and_then(|slot| Arc::downcast::<T>(Arc::clone(slot)).ok())
    }

    /// Lazily initialize and return the type-erased query enrichment payload on this scene.
    pub fn get_or_init_query_enrich_any<T: Send + Sync + 'static>(
        &self,
        init: impl FnOnce() -> T,
    ) -> Option<Arc<T>> {
        let cell = self.query_enrich.as_ref()?;
        if let Some(existing) = cell.get() {
            if let Ok(typed) = Arc::downcast::<T>(Arc::clone(existing)) {
                return Some(typed);
            }
        }
        let stored = cell.get_or_init(|| {
            let val: Arc<dyn std::any::Any + Send + Sync> = Arc::new(init());
            val
        });
        Arc::downcast::<T>(Arc::clone(stored)).ok()
    }

    pub fn query_enrich_cell_any(
        &self,
    ) -> Option<Arc<OnceLock<Arc<dyn std::any::Any + Send + Sync>>>> {
        self.query_enrich.as_ref().map(Arc::clone)
    }

    /// Document identity of the snapshot this scene was built from.
    pub fn doc_id(&self) -> Option<&str> {
        self.doc_id.as_deref()
    }
}

/// Lightweight shared constructor for [`cad_kernel::CanonicalScene`] used by both
/// [`NormalizedScene`] and [`crate::rich_ir::RichSceneIR`] so canonical diagnostics and
/// R*-Tree index wiring live in one single place.
pub struct CanonicalProjectionSpec<'a> {
    pub path: String,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub styles: Vec<cad_kernel::CanonicalVisualStyle>,
    pub clips: Vec<cad_kernel::CanonicalClipRegion>,
    pub entities: Vec<cad_kernel::CanonicalEntity>,
    pub diagnostics: cad_kernel::CanonicalDiagnostics,
    pub shared_rtree: Option<&'a Arc<RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>>>,
}

fn canonical_geometry_for_entity(ent: &SceneEntity) -> Option<cad_kernel::CanonicalGeometry> {
    if let Some(hatch) = ent.hatch.as_deref() {
        let rings: Vec<Vec<[f64; 2]>> = hatch
            .boundary_loops
            .iter()
            .map(|loop_| loop_.points.clone())
            .collect();
        let polygons = cad_kernel::canonical_polygons_from_rings(&rings);
        if !polygons.is_empty() {
            return Some(cad_kernel::CanonicalGeometry::Polygons { polygons });
        }
    }
    if ent.closed && ent.points.len() >= 3 {
        return Some(cad_kernel::CanonicalGeometry::Polygons {
            polygons: vec![cad_kernel::CanonicalPolygon {
                exterior: ent.points.clone(),
                holes: Vec::new(),
            }],
        });
    }
    (ent.points.len() >= 2).then(|| cad_kernel::CanonicalGeometry::Polyline {
        points: ent.points.clone(),
        closed: ent.closed,
    })
}

pub fn build_canonical_scene_shared(
    spec: CanonicalProjectionSpec<'_>,
) -> cad_kernel::CanonicalScene {
    cad_kernel::CanonicalScene::from_indexed_entities(
        spec.path,
        spec.active_layout,
        spec.ucs_deg,
        spec.styles,
        spec.clips,
        spec.entities,
        spec.diagnostics,
        spec.shared_rtree,
    )
}

impl NormalizedScene {
    /// Project this [`NormalizedScene`] into the domain-agnostic [`cad_kernel::CanonicalScene`]
    /// contract (compact `style_id`/`clip_id`/`flags` + shared bulk-loaded R*-Tree + unified diagnostics).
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
                        rgb: layer
                            .and_then(|ls| ls.true_color)
                            .map(|(r, g, b)| [r, g, b])
                            .unwrap_or([255, 255, 255]),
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
                source_document_id: ent.source_document_id,
                handle: ent.handle,
                etype: ent.etype.clone(),
                layer: ent.layer.clone(),
                bbox: ent.bbox,
                length: ent.length,
                area: ent.area,
                geometry: canonical_geometry_for_entity(ent),
                text: ent.text.clone(),
                block_path: ent.block_path.clone(),
                insert_handle_path: ent.insert_handle_path.clone(),
                style_id,
                clip_id: 0,
                flags,
            });
        }
        build_canonical_scene_shared(CanonicalProjectionSpec {
            path: self.path.clone(),
            active_layout: self.active_layout.clone(),
            ucs_deg: self.ucs_deg,
            styles,
            clips: Vec::new(),
            entities,
            diagnostics: cad_kernel::CanonicalDiagnostics {
                depth_truncated_count: self.depth_truncated_count,
                cycle_refs_count: self.cycle_refs_count,
                invalid_entities_skipped: self.invalid_entities_skipped,
                occluded_entities_count: self.occluded_entities_count,
                bbox_outliers_excluded: 0,
                degraded_reasons: self.geometry_reasons(),
            },
            shared_rtree: Some(&self.entity_rtree),
        })
    }

    pub(super) fn estimate_canonical_pre_bytes(&self) -> usize {
        self.entities
            .len()
            .saturating_mul(std::mem::size_of::<cad_kernel::CanonicalEntity>() + 128)
            .saturating_add(self.layers.states.len().saturating_mul(96))
    }

    pub(super) fn estimate_loops_pre_bytes(&self) -> usize {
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
        self.cached_canonical
            .get()
            .map(|entry| &entry.view)
            .ok_or_else(|| "canonical scene cache uninitialized".to_string())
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
                        let mut reasons = self.geometry_reasons();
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

    pub fn dim_samples_view(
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
        self.cached_all_loops
            .get()
            .map(|entry| &entry.loops)
            .ok_or_else(|| "closed loops cache uninitialized".to_string())
    }

    pub(super) fn solve_layout(&self, layers: bool) -> Result<CachedAllLoops, String> {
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

    pub(super) fn layer_loops(&self) -> Result<std::borrow::Cow<'_, CachedAllLoops>, String> {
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
        self.cached_layer_loops
            .get()
            .map(|entry| Cow::Borrowed(&entry.loops))
            .ok_or_else(|| "layer loops cache uninitialized".to_string())
    }

    /// Compatibility accessor. A transient failure must never initialize the scene cache.
    pub fn closed_loops_all(&self) -> &CachedAllLoops {
        static UNAVAILABLE: OnceLock<CachedAllLoops> = OnceLock::new();
        self.try_closed_loops_all().unwrap_or_else(|_| {
            UNAVAILABLE.get_or_init(|| CachedAllLoops::unavailable("loop_view_unavailable".into()))
        })
    }

    // The initializer runs only once. Do not touch other OnceLocks or drop a scene under the LRU lock.
    pub(super) fn charge_lazy_view(&self, bytes: usize) {
        if let Some(cache) = SCENE_CACHE.get() {
            let budget = scene_cache_budget_bytes();
            let removed = lock_scene_cache(cache).charge(self, bytes, budget);
            drop(removed);
        }
    }
}

