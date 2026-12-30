//! Model geometry before flattening. A missing record never implies Z = 0.
use crate::transform::{Mat4, PlacedConic};
use acadrust::{types::Vector3, EntityType};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::mem::{size_of, size_of_val};
use std::sync::Arc;

type Point = [f64; 3];

/// Captured at emission. A derived display row does not prove a missing
/// field in the drawing or in the decoder.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Representation {
    #[default]
    Unspecified,
    InvalidPlacement,
    SolidCorners,
    MaskBoundary,
    HatchBoundary,
    TextAnchor,
    SampledHelix,
    HelixFallback { sampling_limited: bool },
    ShapeAnchor,
    Leader,
    InfiniteLineAnchor,
    TableExtent,
    TableCell,
    Exploded { complete: bool },
    Tolerance,
    DecodedProxy,
    ProxyStroke,
    ProxyText,
    ProxyExtent,
    BoundingBox,
    Dimension,
}

fn xyz(p: Vector3) -> Point {
    [p.x, p.y, p.z]
}
fn vec3(p: Point) -> Vector3 {
    Vector3::new(p[0], p[1], p[2])
}

/// Coordinates below are local to the original entity, in drawing units.
/// Circular centers and planar polyline vertices are OCS, ellipse axes are WCS.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Geometry {
    /// The boundary paths live on the decoded HATCH, in this object plane.
    HatchPlane {
        normal: Point,
        elevation: f64,
    },
    Line {
        ends: [Point; 2],
        normal: Point,
        thickness: f64,
    },
    Point {
        location: Point,
        normal: Point,
        thickness: f64,
        x_axis_angle: f64,
    },
    Circular {
        center: Point,
        radius: f64,
        normal: Point,
        angles: [f64; 2],
        thickness: f64,
    },
    Ellipse {
        center: Point,
        major: Point,
        ratio: f64,
        normal: Point,
        parameters: [f64; 2],
    },
    Planar {
        closed: bool,
        xy_bulge: Box<[[f64; 3]]>,
        attributes: PlanarAttributes,
        normal: Point,
        elevation: f64,
        thickness: f64,
    },
    Polyline {
        closed: bool,
        vertices: Box<[Point]>,
    },
    Spline {
        data: PlacedSpline,
    },
}

/// Width values as exposed by the reader, before applying a lightweight
/// constant width. A reader can materialize inherited widths in the vertices.
/// Indices refer to xy_bulge, including coincident vertices. A zero here
/// does not establish whether the source file contained a DXF field.
#[derive(Debug, Serialize)]
pub struct PlanarAttributes {
    #[serde(flatten)]
    pub widths: Widths,
    pub plinegen: bool,
    pub vertex_overrides: Box<[VertexOverride]>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Widths {
    Lightweight { constant_width: f64 },
    Classic { default_widths: [f64; 2] },
}

/// Compact query projection of the native width information. Values have
/// not been transformed by block placement or viewport scale.
#[derive(Serialize)]
pub(super) struct PolylineWidthSummary {
    const_width: Option<f64>,
    has_varying_width: Option<bool>,
    width_space: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    width_unavailable_reason: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct VertexOverride {
    pub index: usize,
    pub widths: [f64; 2],
    pub vertex_id: i32,
}

impl PlanarAttributes {
    fn capture(
        widths: Widths,
        plinegen: bool,
        vertices: impl Iterator<Item = (f64, f64, i32)>,
    ) -> Self {
        let vertex_overrides = vertices
            .enumerate()
            .filter_map(|(index, (start, end, vertex_id))| {
                (start != 0. || end != 0. || vertex_id != 0).then_some(VertexOverride {
                    index, widths: [start, end], vertex_id,
                })
            })
            .collect();
        Self { widths, plinegen, vertex_overrides }
    }

    fn width_summary(&self, vertex_count: usize, closed: bool) -> PolylineWidthSummary {
        let summary = |const_width, has_varying_width, width_unavailable_reason| PolylineWidthSummary {
            const_width,
            has_varying_width,
            width_space: "source_entity",
            width_unavailable_reason,
        };
        if vertex_count < 2 {
            return summary(None, None, Some("no_polyline_segments"));
        }

        // A vertex controls the width of its outgoing segment. The final
        // vertex only has an outgoing segment on a closed polyline.
        let segments = vertex_count - usize::from(!closed);
        let overrides = &self.vertex_overrides[
            ..self.vertex_overrides.partition_point(|v| v.index < segments)
        ];
        let constant = match self.widths {
            Widths::Lightweight { constant_width } => constant_width,
            Widths::Classic { .. } => 0.0,
        };
        let valid = |w: f64| w.is_finite() && w >= 0.0;
        if !valid(constant) || overrides.iter().flat_map(|v| v.widths).any(|w| !valid(w)) {
            return summary(None, None, Some("invalid_polyline_width"));
        }
        if constant > 0.0 {
            // The decoder does not preserve the presence of zero-valued
            // vertex widths. If the two width modes disagree, do not guess
            // which one was meant to take precedence.
            if overrides.iter().any(|v| v.widths != [0.0; 2])
                && (overrides.len() != segments || overrides.iter().any(|v| v.widths != [constant; 2]))
            {
                return summary(None, None, Some("conflicting_constant_and_vertex_widths"));
            }
            return summary(Some(constant), Some(false), None);
        }

        // DWG stores effective endpoint widths on each classic 2D vertex.
        // DXF already resolves omitted endpoints against its parent defaults
        // during decoding. In both formats a decoded zero stays zero.
        let mut widths = overrides
            .iter()
            .map(|vertex| vertex.widths)
            .chain((overrides.len() < segments).then_some([0.0; 2]))
            .flatten();
        let Some(first) = widths.next() else {
            return summary(None, None, Some("no_polyline_segments"));
        };
        let varying = widths.any(|w| w != first);
        summary((!varying).then_some(first), Some(varying), None)
    }
}

#[derive(Debug, Serialize)]
pub struct NativeSpline {
    pub degree: i32,
    pub knots: Box<[f64]>,
    pub weights: Box<[f64]>,
    pub controls: Box<[Point]>,
    pub fit: Box<[Point]>,
    pub tangents: [Point; 2],
    pub parameterization: i32,
    pub closed: bool,
    pub periodic: bool,
    pub rational: bool,
    pub scenario: Option<i32>,
    pub normal: Point,
    pub reader: SplineReaderFields,
}

/// Decoded fields can include defaults and flags derived by the reader.
/// They do not establish whether a particular record was present in the file.
#[derive(Debug, Serialize)]
pub struct SplineReaderFields {
    pub knot_tolerance: f64,
    pub control_tolerance: f64,
    pub fit_tolerance: f64,
    pub planar: bool,
    pub linear: bool,
    pub cv_frame_visible: bool,
    pub dwg_flags1: i32,
    pub dxf_flags: i16,
    pub explicit_presence: &'static str,
}

#[derive(Debug, Serialize)]
pub struct PlacedSpline {
    #[serde(flatten)]
    pub definition: Arc<NativeSpline>,
    /// Normalized positive homogeneous weights, grouped by continuous part.
    /// Fit-only inputs keep empty knots in the native definition.
    pub placed_parts: Option<crate::curves::SplineControls>,
}

// Only used while walking immutable documents. Handles can repeat across
// XREFs or be missing, so identify a definition by its actual source object.
#[derive(Default)]
pub(super) struct Definitions {
    pub(super) curves: crate::curve_cache::CurveCache,
    splines: HashMap<*const acadrust::entities::Spline, Arc<NativeSpline>>,
    leaves: HashMap<*const EntityType, Arc<Geometry>>,
    /// One dynamic-block index per source document (INSERT handles are local to
    /// each drawing, XREFs included). It lives as long as the build, so every walk
    /// sink of a layout (one per viewport and per run of paper-space entities)
    /// shares the tables it gathered instead of gathering them again.
    dynamic_blocks: HashMap<usize, cad_kernel::DynamicBlockIndex>,
}

impl Definitions {
    /// The effective block name of `ins` in source document `document`, and whether
    /// the INSERT is dynamic, through that document's index for this build.
    pub(super) fn effective_block(
        &mut self,
        document: usize,
        doc: &acadrust::CadDocument,
        ins: &acadrust::entities::Insert,
    ) -> (String, bool) {
        let index = self.dynamic_blocks.entry(document).or_default();
        crate::text_decode::resolve_effective_block_name_in(doc, ins, Some(index))
    }

    fn spline(&mut self, a: &acadrust::entities::Spline) -> Arc<NativeSpline> {
        let raw = self.splines.entry(std::ptr::from_ref(a)).or_insert_with(|| {
            let points = |v: &[Vector3]| v.iter().copied().map(xyz).collect();
            Arc::new(NativeSpline {
                degree: a.degree,
                knots: a.knots.as_slice().into(),
                weights: a.weights.as_slice().into(),
                controls: points(&a.control_points),
                fit: points(&a.fit_points),
                tangents: [xyz(a.begin_tangent), xyz(a.end_tangent)],
                parameterization: a.knot_parameterization,
                closed: a.flags.closed,
                periodic: a.flags.periodic,
                rational: a.flags.rational,
                scenario: a.dwg_scenario,
                normal: xyz(a.normal),
                reader: SplineReaderFields {
                    knot_tolerance: a.knot_tolerance,
                    control_tolerance: a.control_tolerance,
                    fit_tolerance: a.fit_tolerance,
                    planar: a.flags.planar,
                    linear: a.flags.linear,
                    cv_frame_visible: a.cv_frame_visible,
                    dwg_flags1: a.dwg_flags1,
                    dxf_flags: a.dxf_flags,
                    explicit_presence: "insufficient_evidence",
                },
            })
        });
        Arc::clone(raw)
    }
}

#[derive(Default)]
pub(super) struct SpatialBytes {
    placement: Option<*const Placement>,
    basis: Option<*const [f64; 16]>,
    definitions: HashSet<*const NativeSpline>,
    shared: HashSet<*const Geometry>,
    last: Option<*const Geometry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SpatialSource {
    /// Row-major, including the scene's optional XY rotation. None is identity.
    pub placement: Option<Arc<Placement>>,
    pub geometry: Arc<Geometry>,
}

/// Cells of an array differ by translation. Keep the remaining matrix bits
/// unchanged, including reflections, shear, OCS axes and signed zero.
#[derive(Clone, Debug)]
pub struct Placement {
    basis: Option<Arc<[f64; 16]>>,
    origin: [f64; 3],
}

impl Placement {
    pub fn matrix(&self) -> Mat4 {
        let mut m = self.basis.as_deref().copied().unwrap_or(Mat4::IDENTITY.0);
        [m[3], m[7], m[11]] = self.origin;
        Mat4(m)
    }
}

impl Serialize for Placement {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.matrix().0.serialize(serializer)
    }
}

/// Keep only the last placement; unique transforms need no lookup table.
#[derive(Default)]
pub(super) struct Placements(Option<Arc<Placement>>);

impl Placements {
    fn share(&mut self, m: Mat4) -> Option<Arc<Placement>> {
        if m == Mat4::IDENTITY {
            return None;
        }
        let mut linear = m.0;
        let origin = [linear[3], linear[7], linear[11]];
        [linear[3], linear[7], linear[11]] = [0.; 3];
        let same = |a: &[f64; 16]| a.iter().zip(linear).all(|(x,y)| x.to_bits() == y.to_bits());
        let basis = if let Some(last) = self.0.as_ref().filter(|p| {
            same(p.basis.as_deref().unwrap_or(&Mat4::IDENTITY.0))
        }) {
            if last.origin.map(f64::to_bits) == origin.map(f64::to_bits) {
                return Some(Arc::clone(last));
            }
            last.basis.clone()
        } else {
            (!same(&Mat4::IDENTITY.0)).then(|| Arc::new(linear))
        };
        let placement = Arc::new(Placement { basis, origin });
        self.0 = Some(Arc::clone(&placement));
        Some(placement)
    }
}

impl super::SceneEntity {
    /// Disconnected spline rows share one placed control net, but occupy distinct Z ranges.
    pub(super) fn source_z_bounds(&self) -> Option<[f64; 2]> {
        let source = self.spatial.as_ref()?;
        let part = self.spline_map.as_ref().map(|map| map.part_index);
        if let Geometry::Spline { data } = source.geometry.as_ref() {
            if part.is_none() && data.placed_parts.as_ref()?.len() != 1 {
                return None;
            }
        }
        source.z_bounds_for(part)
    }
}

fn vertex_z_range(vertices: impl Iterator<Item = Vector3>) -> Option<[f64; 2]> {
    let mut range = [f64::INFINITY, f64::NEG_INFINITY];
    for p in vertices {
        if !xyz(p).iter().all(|x| x.is_finite()) {
            return None;
        }
        range = [range[0].min(p.z), range[1].max(p.z)];
    }
    (range[0] <= range[1]).then_some(range)
}

fn conic_z_range(c: PlacedConic) -> Option<[f64; 2]> {
    if ![c.center.z, c.u.z, c.v.z, c.start, c.sweep].iter().all(|x| x.is_finite()) {
        return None;
    }
    if c.u.z == 0. && c.v.z == 0. {
        return Some([c.center.z; 2]);
    }
    // Reuse the trimmed XY extrema calculation in the XZ view.
    let xz = crate::transform::ProjectedArc {
        center: (c.center.x, c.center.z),
        u: (c.u.x, c.u.z),
        v: (c.v.x, c.v.z),
        start: c.start,
        sweep: c.sweep,
    };
    let (_, lo, _, hi) = xz.bbox()?;
    // A sub-ulp height change must not certify a horizontal plane.
    let scale = c.center.z.abs().max(c.u.z.hypot(c.v.z));
    let guard = (512. * f64::EPSILON * scale).max(f64::from_bits(1));
    let bounds = [lo - guard, hi + guard];
    bounds.iter().all(|v| v.is_finite()).then_some(bounds)
}

impl SpatialSource {
    pub(super) fn capture(
        e: &EntityType,
        m: Mat4,
        placements: &mut Placements,
        definitions: &mut Definitions,
        in_insert: bool,
        placed_parts: Option<crate::curves::SplineControls>,
    ) -> Option<Self> {
        if !m.0.iter().all(|x| x.is_finite()) {
            return None;
        }
        // Control nets depend on placement. Only the spline definition can be shared.
        let geometry = if let EntityType::Spline(a) = e {
            Arc::new(Geometry::Spline {
                data: PlacedSpline {
                    definition: definitions.spline(a),
                    placed_parts,
                },
            })
        } else if in_insert {
            use std::collections::hash_map::Entry;
            match definitions.leaves.entry(std::ptr::from_ref(e)) {
                Entry::Occupied(entry) => Arc::clone(entry.get()),
                Entry::Vacant(entry) => Arc::clone(entry.insert(Arc::new(Self::native(e)?))),
            }
        } else {
            Arc::new(Self::native(e)?)
        };
        Some(Self {
            placement: placements.share(m),
            geometry,
        })
    }

    fn native(e: &EntityType) -> Option<Geometry> {
        Some(match e {
            EntityType::Hatch(h) => Geometry::HatchPlane {
                normal: xyz(h.normal),
                elevation: h.elevation,
            },
            EntityType::Line(a) => Geometry::Line {
                ends: [xyz(a.start), xyz(a.end)],
                normal: xyz(a.normal),
                thickness: a.thickness,
            },
            EntityType::Point(a) => Geometry::Point {
                location: xyz(a.location),
                normal: xyz(a.normal),
                thickness: a.thickness,
                // acadrust stores DXF 50 in radians; inventory contract exposes DXF degrees.
                x_axis_angle: a.x_axis_angle.to_degrees(),
            },
            EntityType::Circle(a) => Geometry::Circular {
                center: xyz(a.center),
                radius: a.radius,
                normal: xyz(a.normal),
                angles: [0., TAU],
                thickness: a.thickness,
            },
            EntityType::Arc(a) => Geometry::Circular {
                center: xyz(a.center),
                radius: a.radius,
                normal: xyz(a.normal),
                angles: [a.start_angle, a.end_angle],
                thickness: a.thickness,
            },
            EntityType::Ellipse(a) => Geometry::Ellipse {
                center: xyz(a.center),
                major: xyz(a.major_axis),
                ratio: a.minor_axis_ratio,
                normal: xyz(a.normal),
                parameters: [a.start_parameter, a.end_parameter],
            },
            EntityType::LwPolyline(a) => Geometry::Planar {
                closed: a.is_closed,
                attributes: PlanarAttributes::capture(
                    Widths::Lightweight { constant_width: a.constant_width },
                    a.plinegen,
                    a.vertices.iter().map(|v| (v.start_width, v.end_width, v.vertex_id)),
                ),
                xy_bulge: a
                    .vertices
                    .iter()
                    .map(|v| [v.location.x, v.location.y, v.bulge])
                    .collect(),
                normal: xyz(a.normal),
                elevation: a.elevation,
                thickness: a.thickness,
            },
            EntityType::Polyline2D(a) => Geometry::Planar {
                closed: a.flags.is_closed(),
                attributes: PlanarAttributes::capture(
                    Widths::Classic { default_widths: [a.start_width, a.end_width] },
                    a.flags.bits() & acadrust::entities::PolylineFlags::LINETYPE_CONTINUOUS.bits() != 0,
                    a.vertices.iter().map(|v| (v.start_width, v.end_width, v.id)),
                ),
                xy_bulge: a
                    .vertices
                    .iter()
                    .map(|v| [v.location.x, v.location.y, v.bulge])
                    .collect(),
                normal: xyz(a.normal),
                elevation: a.elevation,
                thickness: a.thickness,
            },
            EntityType::Polyline(a) => Geometry::Polyline {
                closed: a.flags.is_closed(),
                vertices: a.vertices.iter().map(|v| xyz(v.location)).collect(),
            },
            EntityType::Polyline3D(a) => Geometry::Polyline {
                closed: a.flags.closed,
                vertices: a.vertices.iter().map(|v| xyz(v.position)).collect(),
            },
            _ => return None,
        })
    }

    pub(super) fn polyline_width_summary(&self) -> Option<PolylineWidthSummary> {
        let Geometry::Planar { closed, xy_bulge, attributes, .. } = self.geometry.as_ref() else {
            return None;
        };
        Some(attributes.width_summary(xy_bulge.len(), *closed))
    }

    pub fn matrix(&self) -> Mat4 {
        self.placement.as_deref().map(Placement::matrix).unwrap_or_default()
    }

    pub fn line(&self) -> Option<[Point; 2]> {
        let Geometry::Line { ends, .. } = *self.geometry else {
            return None;
        };
        let m = self.matrix();
        let p = ends.map(|v| xyz(m.transform_point(vec3(v))));
        p.iter().flatten().all(|x| x.is_finite()).then_some(p)
    }

    pub fn conic(&self) -> Option<PlacedConic> {
        let m = self.matrix();
        let c = match *self.geometry {
            Geometry::Circular {
                center,
                radius,
                normal,
                angles: [a, b],
                ..
            } => m.place_circle(vec3(center), radius, vec3(normal), a, b)?,
            Geometry::Ellipse {
                center,
                major,
                ratio,
                normal,
                parameters: [a, b],
            } => m.place_ellipse_axes(vec3(center), vec3(major), ratio, vec3(normal), a, b)?,
            _ => return None,
        };
        c.xy()?;
        [c.center.z, c.u.z, c.v.z]
            .iter()
            .all(|v| v.is_finite())
            .then_some(c)
    }

    /// Bounds of the defining curve, excluding extrusion. Spline weights must be positive.
    pub fn z_bounds(&self) -> Option<[f64; 2]> {
        self.z_bounds_for(None)
    }

    fn z_bounds_for(&self, part: Option<usize>) -> Option<[f64; 2]> {
        match self.geometry.as_ref() {
            Geometry::Point { location, .. } => {
                return vertex_z_range(std::iter::once(self.matrix().transform_point(vec3(*location))));
            }
            Geometry::Polyline { vertices, .. } => {
                let m = self.matrix();
                return vertex_z_range(vertices.iter().map(|p| m.transform_point(vec3(*p))));
            }
            Geometry::Planar { xy_bulge, normal, elevation, closed, .. } => {
                if !normal.iter().all(|n| n.is_finite()) || *normal == [0.; 3] {
                    return None;
                }
                let world = self.matrix().mul(&Mat4::from_ocs_arbitrary_axis(vec3(*normal)));
                let mut bounds = vertex_z_range(xy_bulge.iter().map(|&[x, y, _]| {
                    world.transform_point(Vector3::new(x, y, *elevation))
                }))?;
                // Even an indeterminate zero-chord bulge stays in its source plane.
                if world.0[8] == 0. && world.0[9] == 0. {
                    return Some(bounds);
                }
                let count = if *closed { xy_bulge.len() } else { xy_bulge.len() - 1 };
                for (i, &[x, y, bulge]) in xy_bulge[..count].iter().enumerate() {
                    if bulge == 0. { continue; }
                    let [a, b, _] = xy_bulge[(i + 1) % xy_bulge.len()];
                    let source = crate::curves::bulge_arc([x, y], [a, b], bulge)?;
                    let r = source.radii.x;
                    let arc = PlacedConic {
                        center: world.transform_point(Vector3::new(source.center.x, source.center.y, *elevation)),
                        u: world.transform_vector(Vector3::new(r, 0., 0.)),
                        v: world.transform_vector(Vector3::new(0., r, 0.)),
                        start: source.start_angle,
                        sweep: source.sweep_angle,
                    };
                    let [lo, hi] = conic_z_range(arc)?;
                    bounds = [bounds[0].min(lo), bounds[1].max(hi)];
                }
                return Some(bounds);
            }
            _ => {}
        }
        if let Some(c) = self.conic() {
            return conic_z_range(c);
        }
        if let Some([a, b]) = self.line() {
            return Some([a[2].min(b[2]), a[2].max(b[2])]);
        }
        let Geometry::Spline { data } = self.geometry.as_ref() else {
            return None;
        };
        let mut range = [f64::INFINITY, f64::NEG_INFINITY];
        let parts = data.placed_parts.as_deref()?;
        let selected = match part {
            Some(i) => std::slice::from_ref(parts.get(i)?),
            None => parts,
        };
        for p in selected.iter().flatten() {
            if !p.iter().all(|v| v.is_finite()) || p[3] <= 0. {
                return None;
            }
            range = [range[0].min(p[2]), range[1].max(p[2])];
        }
        (range[0] <= range[1]).then_some(range)
    }

    pub(super) fn bytes(&self, seen: &mut SpatialBytes) -> usize {
        let counters = 2 * size_of::<usize>();
        // Different placements can reference the same geometry.
        let matrix = self.placement.as_ref().map_or(0, |m| {
            let ptr = Arc::as_ptr(m);
            if seen.placement.replace(ptr) == Some(ptr) {
                0
            } else {
                size_of_val(&**m) + counters + m.basis.as_ref().map_or(0, |basis| {
                    let ptr = Arc::as_ptr(basis);
                    if seen.basis.replace(ptr) == Some(ptr) { 0 } else { size_of_val(&**basis) + counters }
                })
            }
        });
        let addr = Arc::as_ptr(&self.geometry);
        if seen.last.replace(addr) == Some(addr)
            || (Arc::strong_count(&self.geometry) > 1 && !seen.shared.insert(addr))
        {
            return matrix;
        }
        let extra = match self.geometry.as_ref() {
            Geometry::Planar { xy_bulge, attributes, .. } => {
                size_of_val(&**xy_bulge) + size_of_val(&*attributes.vertex_overrides)
            }
            Geometry::Polyline { vertices, .. } => size_of_val(&**vertices),
            Geometry::Spline { data } => {
                let s = &data.definition;
                let raw = if seen.definitions.insert(Arc::as_ptr(s)) {
                    size_of_val(&**s)
                        + counters
                        + size_of_val(&*s.controls)
                        + size_of_val(&*s.fit)
                        + size_of_val(&*s.knots)
                        + size_of_val(&*s.weights)
                } else {
                    0
                };
                raw + data.placed_parts.as_ref().map_or(0, |parts| {
                    super::storage(parts) + parts.iter().map(super::storage).sum::<usize>()
                })
            }
            _ => 0,
        };
        extra + size_of::<Geometry>() + counters + matrix
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planar_vertex_metadata_keeps_indices_and_charges_shared_buffers_once() {
        use acadrust::entities::{LwPolyline, LwVertex};
        let mut poly = LwPolyline::new();
        poly.vertices = vec![LwVertex::from_coords(2., 3.); 3];
        poly.vertices[1].vertex_id = 87;
        poly.vertices[2].end_width = 5.;
        let entity = EntityType::LwPolyline(poly);
        let mut defs = Definitions::default();
        let mut mats = Placements::default();
        let mut capture = || SpatialSource::capture(
            &entity, Mat4::IDENTITY, &mut mats, &mut defs, true, None,
        ).unwrap();
        let a = capture();
        let b = capture();
        assert!(Arc::ptr_eq(&a.geometry, &b.geometry));
        assert_eq!(serde_json::to_value(&a).unwrap()["geometry"]["attributes"]["vertex_overrides"],
            serde_json::json!([
                {"index":1, "widths":[0.,0.], "vertex_id":87},
                {"index":2, "widths":[0.,5.], "vertex_id":0}
            ]));
        let mut seen = SpatialBytes::default();
        assert_eq!(a.bytes(&mut seen), size_of::<Geometry>() + size_of::<[Point; 3]>()
            + 2 * (size_of::<VertexOverride>() + size_of::<usize>()));
        assert_eq!(b.bytes(&mut seen), 0);
    }

    #[test]
    fn same_handle_distinct_inputs_and_nonconsecutive_placements() {
        use acadrust::entities::Line;
        let a = EntityType::Line(Line::from_coords(0., 0., 0., 2., 0., 0.));
        let b = EntityType::Line(Line::from_coords(0., 0., 0., 7., 0., 0.));
        assert_eq!(a.common().handle, b.common().handle);
        let mut defs = Definitions::default();
        let mut mats = Placements::default();
        let mut capture = |e, x| {
            SpatialSource::capture(e, Mat4::translation(x, 0., 0.), &mut mats,
                &mut defs, true, None).unwrap()
        };
        let first = capture(&a, 1.);
        let other = capture(&b, 1.);
        let repeated = capture(&a, 2.);
        drop(defs);
        assert!(Arc::ptr_eq(&first.geometry, &repeated.geometry));
        assert!(!Arc::ptr_eq(&first.geometry, &other.geometry));
        assert_eq!(first.line().unwrap()[1][0], 3.);
        assert_eq!(other.line().unwrap()[1][0], 8.);
        assert_eq!(repeated.line().unwrap()[1][0], 4.);
        let mut bytes = SpatialBytes::default();
        let matrix = size_of::<Placement>() + 2 * size_of::<usize>();
        let geometry = size_of::<Geometry>() + 2 * size_of::<usize>();
        assert_eq!(first.bytes(&mut bytes), geometry + matrix);
        assert_eq!(other.bytes(&mut bytes), geometry);
        assert_eq!(repeated.bytes(&mut bytes), matrix);
        assert_eq!(repeated.clone().bytes(&mut bytes), 0);
    }

    #[test]
    fn repeated_geometry_storage() {
        use super::super::{estimate_scene_bytes, load_or_build_scene_with_rotate, SceneEntity};
        use std::collections::BTreeMap;
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/fixtures/public_dwgs");
        let mut targets = BTreeMap::new();
        for file in ["canteen.dwg", "xref_office/new-office-layout-with-xref.dwg", "lineweights.dwg"] {
            let path = root.join(file);
            let scene = load_or_build_scene_with_rotate(path.to_str().unwrap(), "Model", false).unwrap();
            let mut seen = SpatialBytes::default();
            let mut bytes = 0;
            let mut counts = BTreeMap::new();
            for e in &scene.entities {
                let Some(source) = e.spatial.as_ref() else { continue };
                bytes += source.bytes(&mut seen);
                let ptr = Arc::as_ptr(&source.geometry);
                let (rows, defs) = counts.entry(&e.etype).or_insert((0, HashSet::new()));
                *rows += 1;
                defs.insert(ptr);
                if file == "canteen.dwg" && [0xA28E0, 0xA2579, 0xA2837].contains(&e.handle) {
                    let (raw, placed) = targets.entry(e.handle)
                        .or_insert((HashSet::new(), HashSet::new()));
                    raw.insert(ptr);
                    placed.insert(source.matrix().0.map(f64::to_bits));
                }
            }
            let counts: Vec<_> = counts.into_iter().map(|(k, (n, d))| (k, n, d.len())).collect();
            eprintln!("{file} row={} rows={} capacity={} bytes={bytes} scene={} {counts:?}",
                size_of::<SceneEntity>(), scene.entities.len(), scene.entities.capacity(),
                estimate_scene_bytes(&scene));
        }
        assert_eq!(targets.len(), 3);
        for (handle, (raw, placed)) in targets {
            assert_eq!(placed.len(), 3, "{handle:X}");
            assert_eq!(raw.len(), 1, "{handle:X}");
        }
    }

    #[test]
    fn trimmed_z_range_contains_the_arc_not_the_unused_half() {
        use std::f64::consts::{FRAC_PI_2, PI};
        let arc = |angles, normal| SpatialSource {
            placement: None,
            geometry: Arc::new(Geometry::Circular {
                center: [0., 12., 5.],
                radius: 3.,
                normal,
                angles,
                thickness: 0.,
            }),
        };
        let side = [1., 0., 0.];
        for (angles, expected) in [
            ([0., PI], [12., 15.]),
            ([PI, TAU], [9., 12.]),
            ([-FRAC_PI_2, FRAC_PI_2], [9., 15.]),
            ([0., TAU], [9., 15.]),
            ([PI / 6., PI / 3.], [13.5, 12. + 1.5 * 3_f64.sqrt()]),
        ] {
            let source = arc(angles, side);
            let [lo, hi] = source.z_bounds().unwrap();
            assert!((lo - expected[0]).abs() < 1e-11 && (hi - expected[1]).abs() < 1e-11,
                "{angles:?}: {lo}..{hi}");
            let c = source.conic().unwrap();
            for k in 0..=256 {
                let z = c.point(c.start + c.sweep * k as f64 / 256.).z;
                assert!(lo <= z && z <= hi);
            }
        }
        assert_eq!(arc([0., PI], [0., 0., 1.]).z_bounds(), Some([5., 5.]));
        assert_eq!(arc([0., 0.], side).z_bounds(), None);
    }

    #[test]
    fn identical_handles_keep_distinct_definitions_and_count_each_buffer_once() {
        use acadrust::entities::Spline;
        let left = Spline::from_control_points(1, vec![Vector3::ZERO, Vector3::new(1., 0., 7.)]);
        let mut right = left.clone();
        right.control_points[1].z = 17.;
        assert_eq!(left.common.handle, right.common.handle);
        let mut defs = Definitions::default();
        let a = defs.spline(&left);
        let b = defs.spline(&right);
        let c = defs.spline(&left);
        assert!(Arc::ptr_eq(&a, &c));
        assert!(!Arc::ptr_eq(&a, &b));
        drop(defs);
        assert_eq!(a.controls[1][2], 7.);
        assert_eq!(b.controls[1][2], 17.);
        let raw_bytes = size_of::<NativeSpline>()
            + 2 * size_of::<usize>()
            + size_of_val(&*a.controls)
            + size_of_val(&*a.knots)
            + size_of_val(&*a.weights)
            + size_of_val(&*a.fit);
        let make = |definition| SpatialSource {
            placement: None,
            geometry: Arc::new(Geometry::Spline {
                data: PlacedSpline {
                    definition,
                    placed_parts: Some(vec![vec![[1., 0., 7., 1.]]]),
                },
            }),
        };
        let (a, b, c) = (make(a), make(b), make(c));
        let mut seen = SpatialBytes::default();
        let first = a.bytes(&mut seen);
        assert_eq!(a.bytes(&mut seen), 0);
        assert_eq!(b.bytes(&mut seen), first);
        let placed = c.bytes(&mut seen);
        assert_eq!(first - placed, raw_bytes);
        assert!(placed > size_of::<SpatialSource>() + 2 * size_of::<usize>());
    }

    #[test]
    fn share_identical_placements_without_rounding_or_double_charge() {
        let mut placements = Placements::default();
        assert!(placements.share(Mat4::IDENTITY).is_none());
        let make = |placement| SpatialSource {
            placement,
            geometry: Arc::new(Geometry::Point {
                location: [0.; 3],
                normal: [0., 0., 1.],
                thickness: 0.,
                x_axis_angle: 0.,
            }),
        };
        let m = Mat4::translation(1., 2., 3.);
        let a = make(placements.share(m));
        let b = make(placements.share(m));
        let c = make(placements.share(Mat4::translation(1_f64.next_up(), 2., 3.)));
        assert_eq!(a.matrix(), b.matrix());
        assert_ne!(a.matrix(), c.matrix());
        let mut last = SpatialBytes::default();
        let first = a.bytes(&mut last);
        assert_eq!(
            first - b.bytes(&mut last),
            size_of::<Placement>() + 2 * size_of::<usize>()
        );
        assert_eq!(first, c.bytes(&mut last));
        let affine = m.mul(&Mat4::scale(-2., 0.75, 3.)).mul(&Mat4::rotation_z(0.2));
        let shifted = Mat4::translation(50., 20., 7.).mul(&affine);
        let d = make(placements.share(affine));
        let e = make(placements.share(shifted));
        assert_eq!(e.matrix().0.map(f64::to_bits), shifted.0.map(f64::to_bits));
        assert_eq!(serde_json::to_value(&e.placement).unwrap(), serde_json::json!(shifted.0));
        assert_eq!(d.bytes(&mut last), first + size_of::<[f64; 16]>() + 2 * size_of::<usize>());
        assert_eq!(e.bytes(&mut last), first);
    }
}
