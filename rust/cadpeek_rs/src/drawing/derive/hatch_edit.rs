//! `set` on an existing HATCH (AutoCAD HATCHEDIT): pattern, scale, angle, gradient and boundary.
//! Patterns and boundaries are built by the same code as for `add`. Everything not named stays.
use super::{replace, Appearance, Applied};
use crate::drawing::{
    batch::{handle, hex, Batch},
    curves::{self, HatchSpec},
    entities::positive,
    properties::{self, HatchStyleOpts, Weight},
    schema::{HatchEdgeSpec, HatchGradientSpec, HatchLineSpec, Point},
    transforms::unlocked_on_layout,
};
use crate::text_decode::{coord_is_valid, vec2_is_valid};
use crate::{writeback, CadError};
use acadrust::{
    entities::hatch::{BoundaryEdge, Hatch},
    CadDocument, EntityType, Handle, Vector3,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::f64::consts::{PI, TAU};

/// Radians: half a unit in the fourth decimal place of a degree. Some writers round the DXF
/// line angles (group 53) to four decimals (311.9872), so a stored line can sit this far from
/// the angle its definition gives. A mirrored or different definition is off by whole degrees.
/// Only `lines_match_angle` uses this; an angle that is asked for is never rounded by it.
const STORED_LINE_ANGLE_ROUNDING: f64 = 0.5e-4 * (PI / 180.0);

const BOUNDARY_FIELDS: [&str; 6] = [
    "points",
    "bulges",
    "holes",
    "hole_bulges",
    "edges",
    "hole_edges",
];
pub(in crate::drawing) const FILL_FIELDS: [&str; 5] = [
    "pattern",
    "pattern_scale",
    "pattern_angle",
    "pattern_lines",
    "gradient",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(rename = "op")]
    _op: String,
    handle_hex: String,
    layer: Option<String>,
    lineweight: Option<Weight>,
    color: Option<properties::EntityColor>,
    linetype: Option<String>,
    transparency: Option<properties::EntityTransparency>,
    linetype_scale: Option<f64>,
    pattern: Option<String>,
    pattern_scale: Option<f64>,
    pattern_angle: Option<f64>,
    pattern_lines: Option<Vec<HatchLineSpec>>,
    gradient: Option<HatchGradientSpec>,
    points: Option<Vec<Point>>,
    bulges: Option<Vec<f64>>,
    holes: Option<Vec<Vec<Point>>>,
    hole_bulges: Option<Vec<Vec<f64>>>,
    edges: Option<Vec<HatchEdgeSpec>>,
    hole_edges: Option<Vec<Vec<HatchEdgeSpec>>>,
}

fn invalid(why: impl Into<String>) -> CadError {
    CadError::invalid_args(why.into())
}

/// Whether this `set` names a field that only a HATCH has.
pub(super) fn requested(raw: &Value) -> bool {
    raw["op"] == "set"
        && FILL_FIELDS
            .iter()
            .chain(&BOUNDARY_FIELDS)
            .any(|field| raw.get(field).is_some())
}

/// Whether `a` is `b` plus a whole number of `period`s, up to the rounding of the values
/// themselves (`writeback::close`). A file may store the direction 270 degrees as -90 or 630;
/// any angle that differs by more than that rounding is another direction.
fn same_direction(a: f64, b: f64, period: f64) -> bool {
    let turns = ((a - b) / period).round();
    turns.is_finite() && writeback::close(a, b + turns * period)
}

/// Whether the stored lines of a library pattern run where `pattern_angle` says. A pattern that
/// the library does not know cannot be checked.
fn lines_match_angle(h: &Hatch) -> bool {
    let name = h.pattern.name.to_ascii_uppercase();
    let library = cad_kernel::hatch_patterns::builtin_pat_lines(&name, 1.0, h.pattern_angle);
    let Some(library) = library.filter(|_| !h.is_solid) else {
        return true;
    };
    // A line has no direction, so angles are compared modulo a half turn.
    let same = |a: f64, b: f64| {
        let gap = (a - b).rem_euclid(PI);
        gap.min(PI - gap) <= STORED_LINE_ANGLE_ROUNDING
    };
    h.pattern
        .lines
        .iter()
        .all(|l| library.iter().any(|x| same(l.angle, x.angle)))
        && library
            .iter()
            .all(|x| h.pattern.lines.iter().any(|l| same(l.angle, x.angle)))
}

/// Whether every boundary value is inside `MAX_SAFE_COORD`, the bound `add` holds a new hatch to.
/// A polyline vertex keeps its bulge in z and a spline control point its weight in z, so those
/// need only be finite.
fn boundary_in_bounds(h: &Hatch) -> bool {
    h.paths.iter().flat_map(|p| &p.edges).all(|edge| match edge {
        BoundaryEdge::Line(l) => vec2_is_valid(&l.start) && vec2_is_valid(&l.end),
        BoundaryEdge::CircularArc(a) => vec2_is_valid(&a.center) && coord_is_valid(a.radius),
        BoundaryEdge::EllipticArc(e) => {
            vec2_is_valid(&e.center)
                && vec2_is_valid(&e.major_axis_endpoint)
                && e.minor_axis_ratio.is_finite()
        }
        BoundaryEdge::Polyline(p) => p
            .vertices
            .iter()
            .all(|v| coord_is_valid(v.x) && coord_is_valid(v.y) && v.z.is_finite()),
        BoundaryEdge::Spline(s) => {
            s.control_points
                .iter()
                .all(|v| coord_is_valid(v.x) && coord_is_valid(v.y) && v.z.is_finite())
                && s.fit_points.iter().all(vec2_is_valid)
                && s.knots.iter().all(|k| k.is_finite())
        }
    })
}

/// Whether the scale and every stored definition line stay inside `MAX_SAFE_COORD`. A final
/// scale multiplies the library's offsets and dashes, so a valid scale alone does not keep them in.
fn fill_in_bounds(h: &Hatch) -> bool {
    if h.is_solid {
        return true;
    }
    coord_is_valid(h.pattern_scale)
        && h.pattern_angle.is_finite()
        && h.pattern.lines.iter().all(|l| {
            l.angle.is_finite()
                && vec2_is_valid(&l.base_point)
                && vec2_is_valid(&l.offset)
                && l.dash_lengths.iter().all(|&d| coord_is_valid(d))
        })
}

/// Left behind, a reader takes these for a down-saved gradient and restores it.
fn drop_down_save_colors(h: &mut Hatch, doc: &CadDocument) {
    for app in ["GradientColor1ACI", "GradientColor2ACI"] {
        h.common.extended_data.remove_record(app);
        if let Some(app) = doc.app_ids.get(app) {
            let id = app.handle.value();
            h.common
                .extended_data
                .raw_dwg_eed
                .retain(|(owner, _)| *owner != id);
        }
    }
}

fn request(raw: Value) -> Result<Request, CadError> {
    // JSON.stringify writes NaN and Infinity as null, which would read as "not given".
    let null = FILL_FIELDS
        .iter()
        .chain(&BOUNDARY_FIELDS)
        .find(|field| raw.get(**field).is_some_and(Value::is_null));
    if let Some(field) = null {
        return Err(invalid(format!(
            "{field} must not be null (NaN and Infinity become null in JSON)"
        )));
    }
    if raw.get("expected_old").is_some() {
        return Err(invalid("a HATCH fill or boundary set takes no expected_old (it guards value, text_override and attributes); snapshot_version guards the drawing"));
    }
    serde_json::from_value(raw).map_err(|e| invalid(e.to_string()))
}

fn editable(doc: &CadDocument, e: &EntityType) -> Result<(), CadError> {
    unlocked_on_layout(doc, e).map_err(invalid)?;
    match e {
        EntityType::Hatch(h) if h.is_mpolygon => Err(invalid("MPOLYGON cannot be edited")),
        EntityType::Hatch(h)
            if h.common
                .extended_data
                .get_record("AcadAnnotative")
                .is_some() =>
        {
            Err(invalid(
                "annotative HATCH keeps a pattern per scale and cannot be edited",
            ))
        }
        EntityType::Hatch(_) => Ok(()),
        other => Err(invalid(format!(
            "pattern, gradient and boundary fields require a HATCH, not {}",
            other.as_entity().entity_type()
        ))),
    }
}

impl Request {
    fn changes_boundary(&self) -> bool {
        self.points.is_some()
            || self.bulges.is_some()
            || self.holes.is_some()
            || self.hole_bulges.is_some()
            || self.edges.is_some()
            || self.hole_edges.is_some()
    }

    fn changes_definition(&self) -> bool {
        self.pattern.is_some() || self.pattern_lines.is_some() || self.gradient.is_some()
    }

    /// A plain SOLID fill, which has no direction.
    fn fills_solid(&self) -> bool {
        let named = self
            .pattern
            .as_deref()
            .is_some_and(|n| n.trim().eq_ignore_ascii_case("SOLID"));
        named && self.pattern_lines.is_none() && self.gradient.is_none()
    }

    fn changes_transform(&self) -> bool {
        self.pattern_scale.is_some() || self.pattern_angle.is_some()
    }

    /// Refuse a change that would not look like the values given: angles and new definitions on
    /// a mirrored hatch.
    fn check_orientation(&self, h: &Hatch) -> Result<(), CadError> {
        if self.fills_solid() {
            return Ok(());
        }
        let turns = self.changes_definition() || self.pattern_angle.is_some();
        if turns && h.normal != Vector3::UNIT_Z {
            return Err(invalid("HATCH with a normal other than +Z shows its angles mirrored or tilted; only pattern_scale can change"));
        }
        let both = self.pattern.is_some() && self.pattern_angle.is_some();
        let replaced = self.pattern_lines.is_some() || self.gradient.is_some() || both;
        if turns && !replaced && !lines_match_angle(h) {
            return Err(invalid("the stored pattern lines are not at the stored pattern_angle (a mirrored HATCH, or another definition of this pattern); pass pattern and pattern_angle"));
        }
        Ok(())
    }

    /// Take the new pattern from the builder of `add`. A scale or angle that is not given
    /// stays, when the hatch has one.
    fn redefine(&self, h: &mut Hatch, doc: &CadDocument) -> Result<(), CadError> {
        let filled = self.gradient.is_some() || self.fills_solid();
        if filled && self.changes_transform() {
            return Err(invalid(
                "SOLID and gradient hatches have no pattern_scale or pattern_angle",
            ));
        }
        let lines = !h.is_solid;
        // Only a usable stored value is taken over.
        let scale = Some(h.pattern_scale).filter(|s| lines && s.is_finite() && *s > 0.0);
        let angle = Some(h.pattern_angle)
            .filter(|a| lines && a.is_finite())
            .map(f64::to_degrees);
        let mut fresh = Hatch::solid();
        properties::pattern_in(
            doc,
            &mut fresh,
            HatchStyleOpts {
                name: self.pattern.as_deref(),
                scale: self.pattern_scale.or(scale.filter(|_| !filled)),
                angle: self.pattern_angle.or(angle.filter(|_| !filled)),
                double: Some(lines && h.is_double),
                origin: (!filled)
                    .then(|| h.stored_pattern_origin().map(|p| [p.x, p.y]))
                    .flatten(),
                custom_lines: self.pattern_lines.as_deref(),
                gradient: self.gradient.as_ref(),
                ..Default::default()
            },
        )?;
        if h.gradient_color.enabled && !fresh.gradient_color.enabled {
            drop_down_save_colors(h, doc);
        }
        h.pattern = fresh.pattern;
        h.pattern_type = fresh.pattern_type;
        h.pattern_scale = fresh.pattern_scale;
        h.pattern_angle = fresh.pattern_angle;
        h.gradient_color = fresh.gradient_color;
        h.is_solid = fresh.is_solid;
        h.is_double = fresh.is_double;
        Ok(())
    }

    /// Change scale or angle of the stored definition lines about the pattern origin. This also
    /// works for a pattern that only the file defines.
    fn retransform(&self, h: &mut Hatch) -> Result<(), CadError> {
        if h.is_solid {
            return Err(invalid("SOLID and gradient hatches have no pattern_scale or pattern_angle; pass pattern too"));
        }
        if let Some(scale) = self.pattern_scale {
            let scale = positive(scale, "pattern_scale").map_err(invalid)?;
            let old = positive(h.pattern_scale, "stored pattern_scale (pass pattern too)")
                .map_err(invalid)?;
            if scale != old {
                // acadrust leaves the lines alone for such a factor.
                let factor = scale / old;
                if !factor.is_finite() || factor <= 0.0 {
                    return Err(invalid(format!("pattern_scale {scale} cannot be reached from the stored pattern_scale {old}; pass pattern and pattern_scale")));
                }
                h.scale_pattern_about_origin(factor);
                h.pattern_scale = scale;
            }
        }
        if let Some(degrees) = self.pattern_angle {
            if !h.pattern_angle.is_finite() {
                return Err(invalid("stored pattern_angle is not finite; pass pattern too"));
            }
            // Stored as `add` stores it, so the same values give the same hatch.
            let angle = degrees.rem_euclid(360.0).to_radians();
            // A file may store the same direction as -90 or 450 degrees: then the lines stay
            // untouched instead of turning a full circle. Every other angle turns them, however
            // little it differs.
            if !same_direction(angle, h.pattern_angle, TAU) {
                let turn = angle - h.pattern_angle;
                h.rotate_pattern_about_origin(turn - (turn / TAU).round() * TAU);
            }
            h.pattern_angle = angle;
        }
        Ok(())
    }

    /// Replace the loops of a hatch that no object drives.
    fn rebound(&mut self, h: &mut Hatch) -> Result<(), CadError> {
        if h.is_associative || h.paths.iter().any(|p| !p.boundary_handles.is_empty()) {
            return Err(invalid("cannot replace the boundary of an associative HATCH while it is linked; edit its boundary objects, or use a non-strict edit without on_association reject, which detaches it"));
        }
        if h.normal != Vector3::UNIT_Z {
            return Err(invalid(
                "boundary replacement requires a HATCH in the XY plane",
            ));
        }
        let EntityType::Hatch(next) = curves::hatch(HatchSpec {
            points: self.points.take(),
            bulges: self.bulges.take(),
            holes: self.holes.take().unwrap_or_default(),
            hole_bulges: self.hole_bulges.take(),
            edges: self.edges.take(),
            hole_edges: self.hole_edges.take().unwrap_or_default(),
        })
        .map_err(invalid)?
        else {
            return Err(invalid("internal hatch boundary error"));
        };
        h.paths = next.paths;
        // Seed points belong to the old loops; a new hatch has none.
        h.seed_points.clear();
        Ok(())
    }

    fn appearance(&mut self) -> Appearance {
        Appearance {
            layer: self.layer.take(),
            lineweight: self.lineweight.take(),
            color: self.color.take(),
            linetype: self.linetype.take(),
            transparency: self.transparency.take(),
            linetype_scale: self.linetype_scale.take(),
        }
    }
}

/// Note the values given after a boundary of the hatch changed, see `LateFill`. A hatch that had
/// no line pattern gets both from this operation, given or not.
fn note_late(batch: &mut Batch, id: Handle, h: &Hatch, req: &Request) {
    if !batch.boundary_edited(id, h) {
        return;
    }
    let fresh = h.is_solid && req.changes_definition();
    let late = batch.late_fills.entry(id).or_default();
    late.angle |= fresh || req.pattern_angle.is_some();
    late.scale |= fresh || req.pattern_scale.is_some();
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: Value,
) -> Result<Applied, CadError> {
    let mut req = request(raw)?;
    let id = handle(&req.handle_hex).map_err(invalid)?;
    let before = doc
        .get_entity_arc(id)
        .ok_or_else(|| invalid("unknown edit target"))?;
    editable(doc, &before)?;
    let mut next = (*before).clone();
    let EntityType::Hatch(fill) = &mut next else {
        return Err(invalid("expected HATCH"));
    };
    let boundary = req.changes_boundary();
    if boundary && batch.is_new_linked(id) {
        return Err(invalid("a linked HATCH added in this edit cannot take a new boundary; add it with that boundary, or change it in a separate edit"));
    }
    req.check_orientation(fill)?;
    note_late(batch, id, fill, &req);
    if req.changes_definition() {
        req.redefine(fill, doc)?;
    } else if req.changes_transform() {
        req.retransform(fill)?;
    }
    if boundary {
        req.rebound(fill)?;
        if !boundary_in_bounds(fill) {
            return Err(invalid(
                "HATCH boundary coordinates exceed safe bounds (MAX_SAFE_COORD)",
            ));
        }
    }
    if (req.changes_definition() || req.changes_transform()) && !fill_in_bounds(fill) {
        return Err(invalid("HATCH pattern_scale or pattern lines exceed safe bounds (MAX_SAFE_COORD); pass a smaller pattern_scale or pattern_lines"));
    }
    req.appearance().apply(doc, &mut next).map_err(invalid)?;
    if *before != next {
        replace(doc, id, next).map_err(invalid)?;
        if boundary {
            batch.modified.insert(id);
        } else {
            // Like a restyle: the loops and links stay, so a linked hatch has nothing to follow.
            batch.geometry_kept.insert(id);
        }
    }
    Ok(Applied {
        receipt: json!({"op":"set","handle_hex":hex(id)}),
        handles: vec![id],
        existing: 1,
        appearance_only: !boundary,
    })
}
