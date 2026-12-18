//! Per-row quantities before union and nesting. Only page rows need serialized evidence.
use super::{ArcMetric, ClosedLoopRow, LoopOrigins, NormalizedScene};
use rustc_hash::FxHashSet;
use serde::Serialize;

#[derive(Debug, Clone, Copy, Default)]
pub(super) enum Basis {
    #[default]
    Sampled,
    Contour {
        joined: bool,
        area: bool,
        length: bool,
    },
    Stitched {
        area: bool,
        length: bool,
        approximate: bool,
    },
    Split {
        holes: f64,
    },
}

/// A chord from a to b is replaced by the chord u to v. Compare with
/// the path u-a-b-v to keep both walks closed at the same graph nodes.
/// No claim is made about the topology before clustering.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ChordMovement {
    shift: f64,
    length: f64,
    area: f64,
    pub(super) missing: bool,
}

impl ChordMovement {
    pub(super) fn new(seg: &super::OpenSeg, u: [f64; 2], v: [f64; 2]) -> Self {
        let da = (seg.a.0 - u[0]).hypot(seg.a.1 - u[1]);
        let db = (seg.b.0 - v[0]).hypot(seg.b.1 - v[1]);
        let chord = (v[0] - u[0]).hypot(v[1] - u[1]);
        // Twice the swept area is bounded by the two cross products
        // against the new chord plus the product of the endpoint shifts.
        let area = 0.5 * ((da + db) * chord + da * db);
        Self {
            shift: da.max(db),
            length: da + db,
            area,
            missing: !area.is_finite(),
        }
    }

    pub(super) fn include_coincident(&mut self, other: Self) {
        self.shift = self.shift.max(other.shift);
        self.length = self.length.max(other.length);
        self.area = self.area.max(other.area);
        self.missing |= other.missing;
    }

    pub(super) fn add_edge(&mut self, other: Self) {
        self.shift = self.shift.max(other.shift);
        self.length += other.length;
        self.area += other.area;
        self.missing |= other.missing;
    }

    fn bounds(self, factor: f64) -> Option<Box<MovementBounds>> {
        let shift = self.shift * factor;
        let length = self.length * factor;
        let area = self.area * factor * factor;
        if self.missing
            || ![shift, length, area]
                .iter()
                .all(|v| v.is_finite() && *v >= 0.)
        {
            return None;
        }
        Some(Box::new(MovementBounds {
            scope: "flagged_chords_after_noding_before_union",
            max_endpoint_shift: shift,
            chord_length_change_bound: length,
            swept_area_bound: area,
        }))
    }
}

#[derive(Debug, Clone, Serialize)]
struct MovementBounds {
    scope: &'static str,
    max_endpoint_shift: f64,
    chord_length_change_bound: f64,
    swept_area_bound: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoopMeasurement {
    scope: &'static str,
    source_plane: &'static str,
    scale: f64,
    sampled_outer_area: f64,
    intrinsic_hole_area: f64,
    area_correction: f64,
    sampled_outer_perimeter: f64,
    perimeter_correction: f64,
    area_method: &'static str,
    perimeter_method: &'static str,
    source_records: usize,
    sample_source_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_unavailable_reason: Option<&'static str>,
    perimeter_bounds_before_roundoff: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint_movement_before_roundoff: Option<Box<MovementBounds>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    arc_spline_check: Option<Box<super::curve_check::BoundaryCheck>>,
    error_bound_unavailable_reason: &'static str,
}

impl ClosedLoopRow {
    pub(super) fn measure_row(&self, scene: &NormalizedScene, scale: f64) -> Box<LoopMeasurement> {
        let origins = &self.origins;
        let first = origins
            .contours
            .first()
            .copied()
            .or_else(|| origins.edges.first().map(|(_, edge)| edge.chord[0]));
        let entity = first.and_then(|index| scene.entities.get(index));
        let sample_source_ref = first.and_then(|row| LoopOrigins::source_ref(scene, row));
        let unit = entity.map_or(1., |e| scene.space_scale(&e.space));
        let factor = scale / unit;
        let sampled_outer_area = super::contour_signed_area(&self.vertices).abs() * factor * factor;
        let sampled_outer_perimeter = super::polyline_perimeter(&self.vertices, true) * factor;
        let mut holes = 0.;
        let mut bounds = None;
        let (area_method, perimeter_method, reason) = match origins.basis {
            Basis::Sampled => ("sampled", "sampled", "curve_sampling"),
            Basis::Contour {
                joined,
                area,
                length,
            } => {
                if let Some(arc) = entity
                    .filter(|e| !joined && matches!(e.etype.as_str(), "CIRCLE" | "ARC" | "ELLIPSE"))
                    .and_then(|e| e.projected_arc.as_deref())
                {
                    bounds = ArcMetric::xy(arc.u, arc.v)
                        .bounds(arc.start, arc.sweep)
                        .map(|pair| pair.map(|v| v * factor));
                }
                let method = if joined {
                    "joined_conic"
                } else {
                    "placed_entity"
                };
                (
                    if area { method } else { "sampled" },
                    if length { method } else { "sampled" },
                    if !area || !length {
                        "curve_sampling"
                    } else if joined {
                        "conic_join_tolerance"
                    } else {
                        "placement_and_roundoff"
                    },
                )
            }
            Basis::Split { holes: deduction } => {
                holes = deduction * scale * scale;
                ("even_odd_split", "split_outer", "overlay_quantization")
            }
            Basis::Stitched {
                area,
                length,
                approximate,
            } => (
                if area {
                    "integrated_edges"
                } else {
                    "noded_chords"
                },
                if length {
                    "integrated_edges"
                } else {
                    "noded_chords"
                },
                if approximate {
                    "approximate_edges"
                } else {
                    "noding_and_roundoff"
                },
            ),
        };
        let source_records =
            origins.contours.len() + origins.edges.len() + origins.duplicates.len();
        let source_unavailable_reason =
            sample_source_ref
                .is_none()
                .then_some(if source_records == 0 {
                    "missing_source"
                } else {
                    "unresolved_source_ref"
                });
        let sources = origins.contours.iter().copied()
            .chain(origins.edges.iter().map(|(_, edge)| edge.chord[0]))
            .chain(origins.duplicates.iter().copied());
        let mut visited = FxHashSet::default();
        let plane = super::polygonize::plane(sources.filter(|&row| visited.insert(row)).map(|row| {
            scene.entities.get(row)?.source_z_bounds()
        }));
        Box::new(LoopMeasurement {
            source_plane: plane.err().unwrap_or("horizontal"),
            scope: if scene.active_layout.eq_ignore_ascii_case("Model") {
                "model_xy_before_union"
            } else {
                "paper_xy_before_union"
            },
            scale,
            sampled_outer_area,
            intrinsic_hole_area: holes,
            area_correction: self.area * scale * scale - (sampled_outer_area - holes),
            sampled_outer_perimeter,
            perimeter_correction: self.perimeter * scale - sampled_outer_perimeter,
            area_method,
            perimeter_method,
            source_records,
            sample_source_ref,
            source_unavailable_reason,
            perimeter_bounds_before_roundoff: bounds,
            arc_spline_check: self.boundary_check(scene, factor),
            endpoint_movement_before_roundoff: origins
                .cluster
                .as_ref()
                .filter(|c| c.moved_edges > 0)
                .and_then(|c| c.movement.bounds(factor)),
            error_bound_unavailable_reason: if origins
                .cluster
                .as_ref()
                .is_some_and(|c| c.moved_edges > 0)
            {
                "endpoint_movement"
            } else {
                reason
            },
        })
    }
}
