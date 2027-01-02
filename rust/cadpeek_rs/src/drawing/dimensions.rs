use super::{
    entities::{block_record, point},
    path::Path,
    schema::{Axis, DimensionMode, Point},
    geometry::coords,
};
use crate::CadError;
use acadrust::{
    entities::{
        Dimension, DimensionAligned, DimensionAngular3Pt, DimensionDiameter, DimensionLinear,
        DimensionRadius, Solid,
    },
    tables::DimStyle,
    CadDocument, EntityType, Handle, Vector3,
};
use serde_json::{json, Value};

/// The factor DIMSCALE puts on every size of a style. It mirrors the rule the
/// native exploder draws the text with: 0 (annotative) and non-finite count as 1.
pub(super) fn dimension_scale(style: &DimStyle) -> f64 {
    if style.dimscale.is_finite() && style.dimscale != 0. {
        style.dimscale.abs()
    } else {
        1.
    }
}

/// The height dimension text has on the drawing: DIMTXT times DIMSCALE.
fn text_height(style: &DimStyle) -> f64 {
    style.dimtxt * dimension_scale(style)
}

pub(super) fn resolve(
    doc: &CadDocument,
    batch: &super::batch::Batch,
    raw: &mut Value,
) -> Result<(), String> {
    let obj = raw.as_object_mut().ok_or("missing dimension")?;
    if let Some(key) = obj.remove("of") {
        if obj.contains_key("from") || obj.contains_key("to") {
            return Err("use of or witnesses, not both".into());
        }
        let src = batch.source(doc, key.as_str().ok_or("expected curve reference")?)?;
        let path = Path::new(src)?;
        let [s] = path.spans.as_slice() else {
            return Err("expected one span".into());
        };
        if obj["mode"] == "arc_length" {
            let (center, from, to) = arc_ends(&path, s).map_err(|e| e.message().to_owned())?;
            if obj.contains_key("vertex") {
                return Err("use of or witnesses, not both".into());
            }
            obj.insert("vertex".into(), json!(coords(center)));
            obj.insert("from".into(), json!(coords(from)));
            obj.insert("to".into(), json!(coords(to)));
            return Ok(());
        }
        let (a, b) = match obj["mode"].as_str() {
            Some("aligned") if !path.closed => (s.chord.p0, s.chord.p1),
            Some("radius" | "diameter" | "jogged_radius") => {
                let arc = s.arc.ok_or("expected circular source")?;
                let t = match obj.remove("parameter") {
                    Some(t) => t
                        .as_f64()
                        .filter(|t| (0. ..=1.).contains(t))
                        .ok_or("expected parameter 0..1")?,
                    None if path.closed => 0.,
                    None => 0.5,
                };
                (arc.center, s.at(t))
            }
            _ => return Err("unsupported dimension source".into()),
        };
        obj.insert("from".into(), json!(coords(a)));
        obj.insert("to".into(), json!(coords(b)));
    }
    if matches!(obj["mode"].as_str(), Some("radius" | "diameter")) {
        obj.entry("offset").or_insert(json!(0.));
    }
    Ok(())
}

/// Center, start and end of an arc source, counter-clockwise.
fn arc_ends(
    path: &Path,
    span: &super::path::Span,
) -> Result<(kurbo::Point, kurbo::Point, kurbo::Point), crate::CadError> {
    let arc = span
        .arc
        .filter(|_| !path.closed)
        .ok_or_else(|| crate::CadError::invalid_args("expected an open arc source"))?;
    let (a, b) = (span.chord.p0, span.chord.p1);
    Ok(if arc.sweep_angle < 0. {
        (arc.center, b, a)
    } else {
        (arc.center, a, b)
    })
}

/// What every new dimension gets after its geometry.
pub(super) struct Finish<'a> {
    pub index: usize,
    pub layer: &'a str,
    pub style: &'a str,
    pub text_override: Option<String>,
    pub text_middle_point: Option<Point>,
}

/// Name, style and draw a new dimension into its own `*D` block.
pub(super) fn finish(
    doc: &mut CadDocument,
    mut dim: Dimension,
    place: Finish<'_>,
) -> Result<EntityType, CadError> {
    let style = doc
        .dim_styles
        .get(place.style)
        .ok_or_else(|| CadError::invalid_args("missing dimension style"))?;
    let (name, sizes) = (style.name.clone(), super::dim_modes::Sizes::of(style));
    let base = dim.base_mut();
    if let Some(tmp) = place.text_middle_point {
        if !tmp.iter().all(|v| v.is_finite()) {
            return Err(CadError::invalid_args("text_middle_point must be finite"));
        }
        base.text_middle_point = point(tmp);
    }
    base.text_user_positioned = true;
    base.style_name = name;
    base.common.layer = place.layer.into();
    if let Some(text) = place.text_override {
        super::properties::check_text(&text).map_err(CadError::invalid_args)?;
        base.set_text_override(Some(text));
    }
    base.block_name = format!("*D{}", place.index);
    let owner = block_record(doc, &base.block_name, true).map_err(CadError::invalid_args)?;
    let mut entity = EntityType::Dimension(Box::new(dim));
    let mut parts = graphics(doc, &entity);
    if parts.is_empty() {
        return Err(CadError::runtime("failed to generate dimension graphics"));
    }
    if let EntityType::Dimension(dim) = &entity {
        super::dim_jog::draw(dim, &sizes, &mut parts)?;
    }
    super::dim_modes::settle(&mut entity, &sizes, &parts);
    for mut part in parts {
        part.common_mut().owner_handle = owner;
        doc.add_entity(part).map_err(|e| CadError::runtime(e.to_string()))?;
    }
    Ok(entity)
}

pub(super) fn dimension(
    doc: &mut CadDocument,
    request: &super::dim_modes::Request,
    place: Finish<'_>,
) -> Result<EntityType, String> {
    let &super::dim_modes::Request {
        mode,
        vertex,
        from,
        to,
        axis,
        rotation_deg,
        dim_line_point,
        ext_line_rotation_deg,
        offset,
        jog_at,
        ..
    } = request;
    let text_middle_point = place.text_middle_point;
    let a = point(from);
    let b = point(to);
    let style = doc.dim_styles.get(place.style).ok_or("missing dimension style")?;
    let height = text_height(style);
    let gap = style.dimgap * dimension_scale(style);
    if vertex.is_some() != matches!(mode, DimensionMode::Angular) {
        return Err("only angular dimensions require vertex".into());
    }
    if a == b {
        return Err("coincident dimension points".into());
    }
    if axis.is_some() && rotation_deg.is_some() {
        return Err("use either axis or rotation_deg for linear dimensions, not both".into());
    }
    if let Some(deg) = rotation_deg {
        if !deg.is_finite() {
            return Err("rotation_deg must be finite".into());
        }
        if !matches!(mode, DimensionMode::Linear) {
            return Err("rotation_deg is only supported for linear dimensions".into());
        }
    }
    if let Some(ext_deg) = ext_line_rotation_deg {
        if !ext_deg.is_finite() {
            return Err("ext_line_rotation_deg must be finite".into());
        }
        if !matches!(mode, DimensionMode::Linear) {
            return Err("ext_line_rotation_deg is only supported for linear dimensions".into());
        }
    }
    if let Some(dlp) = dim_line_point {
        if !dlp[0].is_finite() || !dlp[1].is_finite() {
            return Err("dim_line_point must be finite".into());
        }
        if !matches!(
            mode,
            DimensionMode::Linear | DimensionMode::Aligned | DimensionMode::Angular
        ) {
            return Err(
                "dim_line_point is only supported for linear, aligned and angular dimensions"
                    .into(),
            );
        }
    }
    if let Some(tmp) = text_middle_point {
        if !tmp[0].is_finite() || !tmp[1].is_finite() {
            return Err("text_middle_point must be finite".into());
        }
    }
    let mut dim = match (mode, axis, rotation_deg) {
        (DimensionMode::Angular, None, None) => {
            let v = point(vertex.ok_or("missing angle vertex")?);
            if a == v || b == v || (dim_line_point.is_none() && offset <= 0.) {
                return Err("angular requires nonzero rays and positive arc radius offset".into());
            }
            let (u, w) = ((a - v).normalize(), (b - v).normalize());
            if u.cross(&w).z.abs() <= super::path::EPS {
                return Err("angular requires non-collinear rays".into());
            }
            // The arc point (DXF group 10) picks the sector, the reflex one
            // included, and `offset` is then ignored as for linear and
            // aligned dimensions; without one the arc sits `offset` out on
            // the bisector of the smaller sector.
            let minor_bisector = (u + w).normalize();
            let arc = dim_line_point.map_or(v + minor_bisector * offset, point);
            let radius = (arc - v).length();
            if !radius.is_finite() {
                return Err("angular arc radius must be finite".into());
            }
            if radius <= super::path::EPS {
                return Err("angular dim_line_point must not be the vertex".into());
            }
            let (first, second, sweep) = angular_sector(v, a, b, arc);
            if !(sweep > 0. && sweep < std::f64::consts::TAU) {
                return Err("invalid angular sector".into());
            }
            let mut d = DimensionAngular3Pt::new(v, first, second);
            let bisector = if sweep < std::f64::consts::PI {
                minor_bisector
            } else {
                -minor_bisector
            };
            d.definition_point = arc;
            d.base.text_middle_point = v + bisector * (radius + height * 1.6 + gap);
            // Group 42 and the block text both come from acadrust's ray
            // sector of the arc point, the one `AngularFrame::of_points`
            // draws the arc over, not the smaller angle
            // `DimensionAngular3Pt::new` assumes.
            d.base.actual_measurement = d.measurement_radians();
            Dimension::Angular3Pt(d)
        }
        (DimensionMode::Linear, Some(axis), None) => {
            let mut d = if let Some(dlp) = dim_line_point {
                let deg = match axis {
                    Axis::X => 0.0,
                    Axis::Y => 90.0,
                };
                linear_rotated(from, to, deg, offset, Some(dlp), ext_line_rotation_deg, height)?
            } else {
                let mut base_dim = linear(from, to, axis, offset, height)?;
                if let (Dimension::Linear(lin), Some(ext_deg)) = (&mut base_dim, ext_line_rotation_deg) {
                    lin.ext_line_rotation = ext_deg.rem_euclid(360.0).to_radians();
                }
                base_dim
            };
            if let Dimension::Linear(lin) = &mut d {
                lin.refresh_measurement();
            }
            d
        }
        (DimensionMode::Linear, None, Some(deg)) => {
            linear_rotated(from, to, deg, offset, dim_line_point, ext_line_rotation_deg, height)?
        }
        (DimensionMode::Aligned, None, None) => {
            let mut d = DimensionAligned::new(a, b);
            if let Some(dlp) = dim_line_point {
                let p = point(dlp);
                let ab = (b - a).normalize();
                let perp = (p - b) - ab * (p - b).dot(&ab);
                if perp.length() <= super::path::EPS {
                    return Err("aligned dim_line_point must not lie on the witness line".into());
                }
                d.definition_point = p;
                let normal = perp.normalize();
                d.base.text_middle_point = (a + b) * 0.5 + normal * (perp.length() + height);
            } else {
                if offset == 0. {
                    return Err("aligned requires nonzero offset or dim_line_point".into());
                }
                d.set_offset(offset);
                let normal = (d.definition_point - b).normalize();
                d.base.text_middle_point = (a + b) * 0.5 + normal * (offset.abs() + height);
            }
            Dimension::Aligned(d)
        }
        (DimensionMode::Radius | DimensionMode::Diameter, None, None) => {
            if offset < 0. {
                return Err("negative radial offset".into());
            }
            let mut radial = if matches!(mode, DimensionMode::Radius) {
                let mut d = DimensionRadius::new(a, b);
                d.leader_length = offset;
                Dimension::Radius(d)
            } else {
                let mut d = DimensionDiameter::new(b, a + (a - b));
                d.leader_length = offset;
                Dimension::Diameter(d)
            };
            let dir = (b - a).normalize();
            radial.base_mut().text_middle_point = if offset > 0. {
                b + dir * offset
            } else {
                (a + b) * 0.5
            } + Vector3::new(-dir.y, dir.x, 0.) * height;
            radial
        }
        (DimensionMode::Ordinate | DimensionMode::ArcLength | DimensionMode::JoggedRadius, ..) => {
            return Err("unsupported dimension mode".into())
        }
        _ => {
            return Err(
                "linear dimensions require axis or rotation_deg; axis is only valid for linear"
                    .into(),
            )
        }
    };
    if let Some(at) = jog_at {
        super::dim_jog::attach(doc, &mut dim, at).map_err(|e| e.message().to_owned())?;
    }
    finish(doc, dim, place).map_err(|e| e.message().to_owned())
}

/// Of the two sectors the rays from `v` through `a` and `b` make, the one
/// holding `arc`: its first and second points counter-clockwise and its sweep,
/// more than half a turn when `arc` lies outside the smaller sector. This is
/// the sector the native exploder draws the arc in (`AngularFrame::of_points`),
/// so the stored measurement and the drawn arc agree.
///
/// An arc point on either ray belongs to the sector counter-clockwise from
/// `a` to `b`, as in `AngularFrame::of_points` and in acadrust's
/// `DimensionAngular3Pt::measurement_radians` reading the file back, so a
/// decompiled angle whose arc point was snapped onto a line replays as the
/// same sector. The rays are normalized before `atan2` exactly as
/// `of_points` does, so the choice near a ray rounds the way the drawn arc
/// does.
fn angular_sector(v: Vector3, a: Vector3, b: Vector3, arc: Vector3) -> (Vector3, Vector3, f64) {
    use std::f64::consts::TAU;
    let angle = |p: Vector3| p.y.atan2(p.x);
    let start = angle((a - v).normalize());
    let between = (angle((b - v).normalize()) - start).rem_euclid(TAU);
    if (angle(arc - v) - start).rem_euclid(TAU) <= between {
        (a, b, between)
    } else {
        (b, a, TAU - between)
    }
}

fn linear(
    from: Point,
    to: Point,
    axis: Axis,
    offset: f64,
    height: f64,
) -> Result<Dimension, String> {
    let (a, b) = (point(from), point(to));
    let mut dim = match axis {
        Axis::X => DimensionLinear::horizontal(a, b),
        Axis::Y => DimensionLinear::vertical(a, b),
    };
    let (along, across) = match axis {
        Axis::X => (0, 1),
        Axis::Y => (1, 0),
    };
    let mut end = to;
    end[across] = from[across] + offset;
    if from[along] == to[along]
        || !end[across].is_finite()
        || end[across] == from[across]
        || end[across] == to[across]
    {
        return Err("dimension needs a nonzero projection and a separate dimension line".into());
    }
    dim.definition_point = point(end);
    end[along] = from[along] * 0.5 + to[along] * 0.5;
    end[across] += offset.signum()
        * height
        * match axis {
            Axis::X => 1.0,
            Axis::Y => 2.0,
        };
    dim.base.text_middle_point = point(end);
    Ok(Dimension::Linear(dim))
}

fn linear_rotated(
    from: Point,
    to: Point,
    rotation_deg: f64,
    offset: f64,
    dim_line_point: Option<Point>,
    ext_line_rotation_deg: Option<f64>,
    height: f64,
) -> Result<Dimension, String> {
    let (a, b) = (point(from), point(to));
    let degrees = rotation_deg.rem_euclid(360.0);
    // Floating-point remainder can round a tiny negative input to 360.0.
    let theta = if degrees > 0.0 && degrees < 360.0 {
        degrees.to_radians()
    } else {
        0.0
    };
    let u = Vector3::new(theta.cos(), theta.sin(), 0.0);
    let n = Vector3::new(-theta.sin(), theta.cos(), 0.0);
    let delta = b - a;
    let span = delta.x.hypot(delta.y);
    let proj = delta.dot(&u);
    if !span.is_finite() || !proj.is_finite() || proj.abs() <= 8.0 * f64::EPSILON * span {
        return Err("rotated linear dimension needs a nonzero projection along rotation_deg".into());
    }
    let a_n = a.dot(&n);
    let b_n = b.dot(&n);
    let (def_pt, line_n, sign) = if let Some(dlp) = dim_line_point {
        let p = point(dlp);
        let p_n = p.dot(&n);
        if (p_n - a_n).abs() <= super::path::EPS && (p_n - b_n).abs() <= super::path::EPS {
            return Err("dim_line_point must be separated from the witness points".into());
        }
        let s = if p_n >= 0.5 * (a_n + b_n) { 1.0 } else { -1.0 };
        (p, p_n, s)
    } else {
        if !offset.is_finite() || offset == 0.0 {
            return Err(
                "rotated linear dimension requires nonzero offset or dim_line_point".into(),
            );
        }
        let target_n = a_n + offset;
        if (target_n - a_n).abs() <= super::path::EPS || (target_n - b_n).abs() <= super::path::EPS
        {
            return Err("dimension needs a separate dimension line".into());
        }
        let b_u = b.dot(&u);
        (u * b_u + n * target_n, target_n, offset.signum())
    };
    let mut dim = DimensionLinear::new(a, b);
    dim.rotation = theta;
    if let Some(ext_deg) = ext_line_rotation_deg {
        dim.ext_line_rotation = ext_deg.rem_euclid(360.0).to_radians();
    }
    dim.definition_point = def_pt;
    let mid_u = 0.5 * (a.dot(&u) + b.dot(&u));
    dim.base.text_middle_point = u * mid_u + n * (line_n + sign * height * 1.2);
    dim.refresh_measurement();
    Ok(Dimension::Linear(dim))
}

// The native exploder provides witnesses and formatted text, but omits
// radial heads and ignores DIMTSZ when building the cached display block.
fn graphics(doc: &mut CadDocument, e: &EntityType) -> Vec<EntityType> {
    if let Some(parts) = super::dim_modes::graphics(doc, e) {
        return with_defpoints(doc, parts);
    }
    let mut parts = doc.explode_entity(e);
    let EntityType::Dimension(dim) = e else {
        return parts;
    };
    let base = dim.base();
    let Some(style) = doc.dim_styles.get(&base.style_name) else {
        return parts;
    };
    let size = style.dimasz * dimension_scale(style);
    let tick = style.dimtsz * dimension_scale(style);
    let head = |tip: Vector3, toward: Vector3| {
        let u = (toward - tip).normalize() * size;
        let v = Vector3::new(-u.y, u.x, 0.) * (1. / 6.);
        EntityType::Solid(Box::new(Solid::triangle(tip, tip + u + v, tip + u - v)))
    };
    let radial = match dim.as_ref() {
        Dimension::Radius(d) => Some((d.angle_vertex, d.definition_point, d.leader_length)),
        Dimension::Diameter(d) => Some((d.definition_point, d.angle_vertex, d.leader_length)),
        _ => None,
    };
    // The upstream exploder signs diameters with U+2205 (EMPTY SET); the
    // AutoCAD diameter sign is U+00D8 (Ø, written as %%c). Rewrite the
    // auto-inserted prefix so readback round-trips the correct character.
    // upstream only inserts the prefix when DIMPOST holds no `<>`, so the
    // rewrite must share that gate or user template text containing ∅ would
    // be corrupted
    if matches!(dim.as_ref(), Dimension::Diameter(_))
        && base.text_override().is_none()
        && !style.dimpost.contains("<>")
    {
        for part in &mut parts {
            if let EntityType::MText(t) = part {
                // the exploded value carries the literal escape sequence
                // `\U+2205` (ASCII), and with no user override the only one
                // present is the upstream-inserted diameter prefix
                t.value = t.value.replacen("\\U+2205", "\\U+00D8", 1);
            }
        }
    }
    if let Some((a, b, extra)) = radial {
        parts.push(head(b, a));
        if matches!(dim.as_ref(), Dimension::Diameter(_)) {
            parts.push(head(a, b))
        }
        if extra > 0. {
            parts.push(EntityType::Line(acadrust::Line::from_points(
                b,
                b + (b - a).normalize() * extra,
            )))
        }
    }
    if tick > 0. {
        for p in &mut parts {
            if let EntityType::Solid(s) = p {
                let tip = s.first_corner;
                let u = ((s.second_corner + s.third_corner) * 0.5 - tip).normalize();
                let v = Vector3::new(u.x - u.y, u.x + u.y, 0.)
                    * (tick * std::f64::consts::FRAC_1_SQRT_2);
                let mut l = acadrust::Line::from_points(tip - v, tip + v);
                l.common = s.common.clone();
                *p = EntityType::Line(l);
            }
        }
    }
    with_defpoints(doc, parts)
}

/// Make the Defpoints layer when a part is on it.
fn with_defpoints(doc: &mut CadDocument, parts: Vec<EntityType>) -> Vec<EntityType> {
    if parts
        .iter()
        .any(|p| p.common().layer.eq_ignore_ascii_case("Defpoints"))
        && !doc.layers.contains("Defpoints")
    {
        let mut layer = acadrust::tables::Layer::new("Defpoints");
        layer.handle = doc.allocate_handle();
        layer.is_plottable = false;
        doc.layers.add_or_replace(layer);
    }
    parts
}

/// Add the new dimension styles of an edit.
pub(super) fn add_styles(
    doc: &mut CadDocument,
    new: Vec<super::schema::Style>,
) -> Result<(), crate::CadError> {
    if new.len() > 128 {
        return Err(crate::CadError::invalid_args("maximum 128 dimension styles"));
    }
    styles(doc, new).map_err(crate::CadError::invalid_args)
}

pub(super) fn styles(
    doc: &mut CadDocument,
    styles: Vec<super::schema::Style>,
) -> Result<(), String> {
    use super::entities::{positive, valid_name};

    for s in styles {
        let based_on = s.based_on.as_deref();
        let has_source = based_on.is_some();
        if !valid_name(&s.name)
            || doc.dim_styles.contains(&s.name)
            || s.decimals.is_some_and(|d| !(0..=8).contains(&d))
        {
            return Err("invalid dimension style name or decimals".into());
        }
        if !has_source && s.text_height.is_none() {
            return Err("text_height is required unless based_on is set".into());
        }

        let source_name = based_on.unwrap_or("Standard");
        let mut style = doc
            .dim_styles
            .get(source_name)
            .ok_or_else(|| {
                if has_source {
                    format!("unknown dimension style: {source_name}")
                } else {
                    "missing Standard".to_string()
                }
            })?
            .clone();

        style.handle = doc.allocate_handle();
        style.name = s.name;

        if !has_source {
            // Preserve the established behavior for styles created from Standard:
            // sizes are drawing sizes and the default DIMSCALE is one.
            style.dimscale = 1.;
            style.annotative = false;
        }
        if let Some(scale) = s.scale {
            style.dimscale = positive(scale, "scale")?;
            style.annotative = false;
        }

        if let Some(text_height) = s.text_height {
            style.dimtxt = positive(text_height, "text_height")?;
        }
        let h = style.dimtxt;

        if let Some(arrow_size) = s.arrow_size {
            style.dimasz = positive(arrow_size, "arrow_size")?;
        } else if !has_source {
            style.dimasz = positive(h * 0.7, "arrow_size")?;
        }

        if !has_source {
            style.dimcen = h * super::settings::CENTER_MARK_PER_HEIGHT;
        }

        if let Some(decimals) = s.decimals {
            style.dimdec = decimals;
            style.dimadec = decimals;
        } else if !has_source {
            style.dimdec = 3;
            style.dimadec = style.dimdec;
        }

        if let Some(arrow_type) = s.arrow_type.as_deref() {
            style.dimtsz = match arrow_type {
                "architectural_tick" => style.dimasz,
                "closed_filled" => 0.,
                _ => return Err("invalid arrow_type".into()),
            };
        } else if !has_source {
            style.dimtsz = 0.;
        } else if s.arrow_size.is_some() && style.dimtsz > 0. {
            // Preserve inherited architectural ticks while syncing tick size to the overridden arrow_size.
            style.dimtsz = style.dimasz;
        }

        if let Some(extension_length) = s.extension_length {
            style.dimexe = extension_length;
        } else if !has_source {
            style.dimexe = h * 0.5;
        }
        if let Some(extension_offset) = s.extension_offset {
            style.dimexo = extension_offset;
        } else if !has_source {
            style.dimexo = h * 0.25;
        }
        if let Some(text_gap) = s.text_gap {
            style.dimgap = text_gap;
        }
        if style.dimexe < 0. || style.dimexo < 0. || style.dimgap < 0. {
            return Err("negative dimension style spacing".into());
        }

        doc.dim_styles.add(style).map_err(|e| e.to_string())?;
    }
    Ok(())
}

// A DIMASSOC may point to an edited label's dimension, never to geometry
// being changed. Require both links and the exact private dictionary entry.
pub(super) fn label_association(doc: &CadDocument, h: Handle) -> Option<Handle> {
    let id = association_entry(doc, h)?;
    let c = doc.get_entity(h)?.common();
    (c.reactors.is_empty() || c.reactors == [id]).then_some(id)
}

pub(super) fn association_entry(doc: &CadDocument, h: Handle) -> Option<Handle> {
    use acadrust::objects::{AssociativeData, ObjectType};
    let c = doc.get_entity(h)?.common();

    let owner = c.xdictionary_handle?;
    let ObjectType::Dictionary(dict) = doc.objects.get(&owner)? else {
        return None;
    };
    let id = dict.get("ACAD_DIMASSOC")?;
    let ObjectType::Associative(assoc) = doc.objects.get(&id)? else {
        return None;
    };
    let AssociativeData::DimensionAssociation(data) = &assoc.data else {
        return None;
    };
    (dict.owner == h
        && dict.entries.len() == 1
        && dict.handle == owner
        && dict.reactors.is_empty()
        && dict.xdictionary_handle.is_none()
        && assoc.owner == owner
        && assoc.handle == id
        && data.dimension == h)
        .then_some(id)
}

// Only these three complete MTEXT line alignment controls are transparent
// for literal comparison. Preserve the control on replacement.
pub(super) fn label_content(value: &str) -> &str {
    [r"\A0;", r"\A1;", r"\A2;"]
        .into_iter()
        .find_map(|prefix| value.strip_prefix(prefix))
        .unwrap_or(value)
}

fn set_label(doc: &mut CadDocument, id: Handle, value: &str) -> Result<(), String> {
    let Some(EntityType::MText(label)) = doc.get_entity_mut(id) else {
        return Err("lost dimension label".into());
    };
    let start = label.value.len() - label_content(&label.value).len();
    label.value.replace_range(start.., value);
    label.common.raw_record = None;
    Ok(())
}

// A private dimension block can place its single centered MTEXT away from
// the nominal midpoint (justification, text gap or an elevated dimension).
// Identify it by ownership and uniqueness, never a distance threshold.
// Leave the original linework, arrows, style, alignment and handles in place.
fn display_label(
    doc: &CadDocument,
    d: &Dimension,
    owner: Handle,
    ids: &[Handle],
) -> Result<Option<Handle>, String> {
    let mut found = None;
    for &id in ids {
        let entity = doc.get_entity(id).ok_or("missing dimension graphics")?;
        if entity.common().owner_handle != owner {
            return Err("foreign dimension graphic".into());
        }
        match entity {
            EntityType::Text(_) => return Ok(None),
            EntityType::MText(t) => {
                let explicit = d.base().text_override().filter(|s| *s != "<>");
                if found.is_some()
                    || (t.insertion_point != d.base().text_middle_point
                        && (t.attachment_point
                            != acadrust::entities::AttachmentPoint::MiddleCenter
                            || t.normal != Vector3::UNIT_Z
                            || t.column_data.column_type != 0))
                    || explicit.is_some_and(|s| s != label_content(&t.value))
                    || t.value.contains("%<")
                    || t.common.xdictionary_handle.is_some()
                    || !t.common.reactors.is_empty()
                    || doc
                        .layers
                        .get(&t.common.layer)
                        .is_none_or(|l| l.is_locked())
                {
                    return Ok(None);
                }
                found = Some(id);
            }
            _ => {}
        }
    }
    Ok(found)
}

fn scale_labels(
    doc: &CadDocument,
    d: &Dimension,
    blocks: &[Handle],
) -> Result<Vec<Handle>, String> {
    let mut labels = Vec::new();
    for &owner in blocks {
        let block = doc
            .block_records
            .iter()
            .find(|b| b.handle == owner)
            .filter(|b| b.is_anonymous() && b.name.starts_with("*D"))
            .ok_or("missing scale display block")?;
        if doc.entities().any(|e| match e {
            EntityType::Dimension(other) => {
                other.base().common.handle != d.base().common.handle
                    && other.base().block_name.eq_ignore_ascii_case(&block.name)
            }
            _ => cad_kernel::as_insert(e)
                .is_some_and(|i| i.block_name.eq_ignore_ascii_case(&block.name)),
        }) {
            return Err("shared scale display block".into());
        }
        labels.push(
            display_label(doc, d, owner, &block.entity_handles)?
                .ok_or("ambiguous scale display label")?,
        );
    }
    Ok(labels)
}

fn reposition(
    doc: &CadDocument,
    d: &mut DimensionLinear,
    offset: Option<f64>,
    from: Option<Point>,
    to: Option<Point>,
) -> Result<(), String> {
    let old = d.definition_point - d.first_point;
    if let Some(p) = from {
        d.first_point = point(p);
    }
    if let Some(p) = to {
        d.second_point = point(p);
    }
    d.refresh_measurement();
    let (axis, f, t) = if d.rotation == 0. {
        (Axis::X, d.first_point.y, d.second_point.y)
    } else if (d.rotation - std::f64::consts::FRAC_PI_2).abs() < 1e-12 {
        (Axis::Y, d.first_point.x, d.second_point.x)
    } else {
        return Err("offset requires X or Y dimension".into());
    };
    let v = offset.unwrap_or(match axis {
        Axis::X => old.y,
        Axis::Y => old.x,
    });
    let new = f + v;
    if !new.is_finite() || new == f || new == t {
        return Err("invalid dimension offset".into());
    }
    let height = text_height(doc.dim_styles.get(&d.base.style_name).ok_or("unknown dimension style")?);
    match axis {
        Axis::X => {
            if d.first_point.x == d.second_point.x {
                return Err("zero projection".into());
            }
            d.definition_point.x = d.second_point.x;
            d.definition_point.y = new;
            d.base.text_middle_point.x = (d.first_point.x + d.second_point.x) * 0.5;
            d.base.text_middle_point.y = new + v.signum() * height;
        }
        Axis::Y => {
            if d.first_point.y == d.second_point.y {
                return Err("zero projection".into());
            }
            d.definition_point.y = d.second_point.y;
            d.definition_point.x = new;
            d.base.text_middle_point.y = (d.first_point.y + d.second_point.y) * 0.5;
            d.base.text_middle_point.x = new + v.signum() * 2. * height;
        }
    }
    Ok(())
}

/// The graphics of a DIMENSION name its layer themselves, so they have to change with it.
/// Definition points stay on their own layer. Other objects have no such graphics.
pub(super) fn move_graphics_to_layer(
    doc: &mut CadDocument,
    batch: &mut super::batch::Batch,
    before: &EntityType,
    next: &acadrust::entities::EntityCommon,
) -> Result<(), String> {
    let EntityType::Dimension(dim) = before else {
        return Ok(());
    };
    let common = &dim.base().common;
    let Some(block) = doc.block_records.get(&dim.base().block_name) else {
        return Ok(());
    };
    let follows = |id: &Handle| {
        doc.get_entity(*id).is_some_and(|part| {
            !matches!(part, EntityType::Point(_))
                && part.common().layer.eq_ignore_ascii_case(&common.layer)
        })
    };
    // A second layer change moves the same parts. By then, other parts can be on that layer too.
    let parts = batch
        .dimension_parts
        .entry(common.handle)
        .or_insert_with(|| block.entity_handles.iter().copied().filter(follows).collect())
        .clone();
    if parts.is_empty() {
        return Ok(());
    }
    if !block.is_anonymous() {
        return Err(format!("dimension graphics in the named block {}", block.name));
    }
    if shared_block(doc, common.handle, &block.name) {
        return Err("shared dimension block".into());
    }
    for id in parts {
        let part = doc.get_entity_mut(id).ok_or("lost graphics")?.common_mut();
        part.layer = next.layer.clone();
        part.layer_handle = next.layer_handle;
        part.raw_record = None;
        batch.geometry_kept.insert(id);
    }
    Ok(())
}

fn shared_block(doc: &CadDocument, h: Handle, name: &str) -> bool {
    doc.entities().any(|e| match e {
        EntityType::Dimension(other) => {
            other.base().common.handle != h && other.base().block_name.eq_ignore_ascii_case(name)
        }
        _ => cad_kernel::as_insert(e).is_some_and(|v| v.block_name.eq_ignore_ascii_case(name)),
    })
}

/// Preserve handles of the original, private, style-generated DIMENSION graphics.
/// Never replace a shared block or overwrite hand-edited graphics.
pub(super) fn update(
    doc: &mut CadDocument,
    batch: &mut super::batch::Batch,
    h: Handle,
    text: Option<String>,
    offset: Option<f64>,
    from: Option<Point>,
    to: Option<Point>,
) -> Result<(), String> {
    let src = doc.get_entity_arc(h).ok_or("missing dimension")?;
    let mut next = (*src).clone();
    let EntityType::Dimension(dim) = &mut next else {
        return Err("expected DIMENSION".into());
    };
    let base = dim.base();
    let c = &base.common;
    let literal = text.as_deref().filter(|s| {
        offset.is_none()
            && from.is_none()
            && to.is_none()
            && !s.trim().is_empty()
            && !s.contains("<>")
            && !s.contains("%<")
            && !s.contains(['{', '}', '\\'])
    });
    let (first, second) = match dim.as_ref() {
        Dimension::Linear(d) => (d.first_point, d.second_point),
        Dimension::Aligned(d) if literal.is_some() => (d.first_point, d.second_point),
        Dimension::Angular2Ln(d) if literal.is_some() => (d.first_point, d.second_point),
        _ => return Err("expected linear dimension or supported label edit".into()),
    };
    let association = label_association(doc, h);
    let contexts = literal.and_then(|_| crate::writeback::context_blocks(doc, &src));
    let annotated = literal.is_some() && crate::writeback::single_scale_label(doc, &src).is_some();
    if super::layout_space::of(doc, &src).is_none()
        || doc.layers.get(&c.layer).is_none_or(|l| l.is_locked())
        || ((c.xdictionary_handle.is_some() || !c.reactors.is_empty())
            && !annotated
            && contexts.is_none()
            && (literal.is_none() || association.is_none()))
        || base.normal != Vector3::UNIT_Z
        || !first.z.is_finite()
        || first.z != second.z
        || (first.z != 0. && literal.is_none())
    {
        return Err("expected an independent XY dimension of Model or a sheet".into());
    }
    let name = &base.block_name;
    let b = doc
        .block_records
        .get(name)
        .filter(|b| b.is_anonymous() && name.starts_with("*D"))
        .ok_or("missing private display block")?;
    if shared_block(doc, h, name) {
        return Err("shared dimension block".into());
    }
    let ids = b.entity_handles.clone();
    if let Some(value) = literal {
        super::properties::check_text(value)?;
        if let Some(id) = display_label(doc, dim, b.handle, &ids)? {
            let labels = match &contexts {
                Some(blocks) => scale_labels(doc, dim, blocks)?,
                None => vec![id],
            };
            for member in labels {
                set_label(doc, member, value)?;
                batch.modified.insert(member);
            }
            dim.base_mut().set_text_override(Some(value.to_owned()));
            next.common_mut().raw_record = None;
            *doc.get_entity_mut(h).ok_or("lost dimension")? = next;
            if annotated {
                batch.annotation_labels.insert(h);
            }
            if let Some(assoc) = association {
                batch.dimension_edges.insert((assoc, h));
            }
            return Ok(());
        }
        if annotated || contexts.is_some() {
            return Err("cannot identify annotated dimension label".into());
        }
        if association.is_some() {
            return Err("cannot identify associated dimension label".into());
        }
    }
    // Regeneration supports linear dimensions in the XY plane only.
    let Dimension::Linear(d) = dim.as_mut() else {
        return Err("cannot identify aligned dimension label".into());
    };
    if first.z != 0. {
        return Err("cannot identify elevated dimension label".into());
    }
    if let Some(s) = text {
        super::properties::check_text(&s)?;
        d.base.set_text_override(Some(s));
    }
    if offset.is_some() || from.is_some() || to.is_some() {
        let before = d.definition_point;
        reposition(doc, d, offset, from, to)?;
        let shift = d.definition_point - before;
        let across = match dim.as_ref() {
            Dimension::Linear(d) => Vector3::new(-d.rotation.sin(), d.rotation.cos(), 0.),
            _ => Vector3::ZERO,
        };
        super::dim_jog::carry(dim, |at| at + across * shift.dot(&across)).map_err(|e| e.message().to_owned())?;
    }
    // acadrust explodes an existing *D block verbatim. Regenerate both
    // graphics sets from their witnesses and style, not that cached block.
    let mut regenerate = |e: &EntityType| {
        let mut detached = e.clone();
        if let EntityType::Dimension(dim) = &mut detached {
            dim.base_mut().block_name.clear();
        }
        let mut parts = graphics(doc, &detached);
        if let EntityType::Dimension(dim) = &detached {
            let style = doc.dim_styles.get(&dim.base().style_name).ok_or("unknown dimension style")?;
            super::dim_jog::draw(dim, &super::dim_modes::Sizes::of(style), &mut parts)
                .map_err(|e| e.message().to_owned())?;
        }
        Ok::<_, String>(parts)
    };
    let old = regenerate(&src)?;
    let parts = regenerate(&next)?;
    if ids.is_empty() || ids.len() != old.len() || ids.len() != parts.len() {
        return Err("dimension graphics topology changed".into());
    }
    for ((id, before), mut part) in ids.into_iter().zip(old).zip(parts) {
        let actual = doc.get_entity(id).ok_or("missing graphics")?;
        if !crate::writeback::same_geometry_payload(actual, &before)
            || actual.as_entity().entity_type() != part.as_entity().entity_type()
            || actual.common().xdictionary_handle.is_some()
            || !actual.common().reactors.is_empty()
        {
            return Err(format!("nonstandard dimension graphics at {id}"));
        }
        *part.common_mut() = actual.common().clone();
        part.common_mut().raw_record = None;
        *doc.get_entity_mut(id).ok_or("lost graphics")? = part;
        batch.modified.insert(id);
    }
    next.common_mut().raw_record = None;
    *doc.get_entity_mut(h).ok_or("lost dimension")? = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimension_graphics_does_not_duplicate_upstream_symbols() {
        let mut doc = CadDocument::new();

        let rad = EntityType::Dimension(Box::new(Dimension::Radius(DimensionRadius::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(50.0, 0.0, 0.0),
        ))));
        let rad_texts: Vec<String> = graphics(&mut doc, &rad)
            .into_iter()
            .filter_map(|e| match e {
                EntityType::MText(t) => Some(t.value),
                _ => None,
            })
            .collect();
        assert_eq!(rad_texts.len(), 1);
        assert!(
            rad_texts[0].contains('R') && !rad_texts[0].contains("RR"),
            "unexpected radius MText: {:?}",
            rad_texts[0]
        );

        let dia = EntityType::Dimension(Box::new(Dimension::Diameter(DimensionDiameter::new(
            Vector3::new(-50.0, 0.0, 0.0),
            Vector3::new(50.0, 0.0, 0.0),
        ))));
        let dia_texts: Vec<String> = graphics(&mut doc, &dia)
            .into_iter()
            .filter_map(|e| match e {
                EntityType::MText(t) => Some(t.value),
                _ => None,
            })
            .collect();
        assert_eq!(dia_texts.len(), 1);
        // the diameter sign must be the AutoCAD diameter glyph U+00D8 (Ø),
        // in whichever MTEXT encoding it surfaces — never U+2205 (empty set)
        assert!(
            !dia_texts[0].contains('\u{2205}') && !dia_texts[0].contains("\\U+2205"),
            "diameter must not be signed with U+2205: {:?}",
            dia_texts[0]
        );
        let dia_sym_count = dia_texts[0].matches('\u{00d8}').count()
            + dia_texts[0].matches("\\U+00D8").count()
            + dia_texts[0].matches("%%c").count()
            + dia_texts[0].matches("%%C").count();
        assert_eq!(
            dia_sym_count, 1,
            "expected single diameter symbol in MText: {:?}",
            dia_texts[0]
        );

        let mut ang_dim = DimensionAngular3Pt::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(100.0, 0.0, 0.0),
            Vector3::new(0.0, 100.0, 0.0),
        );
        ang_dim.definition_point = Vector3::new(40.0, 40.0, 0.0);
        let ang = EntityType::Dimension(Box::new(Dimension::Angular3Pt(ang_dim)));
        let ang_texts: Vec<String> = graphics(&mut doc, &ang)
            .into_iter()
            .filter_map(|e| match e {
                EntityType::MText(t) => Some(t.value),
                _ => None,
            })
            .collect();
        assert_eq!(ang_texts.len(), 1);
        let deg_sym_count = ang_texts[0].matches('\u{00b0}').count()
            + ang_texts[0].matches("\\U+00B0").count()
            + ang_texts[0].matches("%%d").count()
            + ang_texts[0].matches("%%D").count();
        assert_eq!(
            deg_sym_count, 1,
            "expected single degree symbol in MText: {:?}",
            ang_texts[0]
        );
    }

    const TEXT_HEIGHT: f64 = 2.5;
    const TEXT_GAP: f64 = 1.0;
    /// DIMSCALE as stored, and the factor it stands for.
    const SCALES: [(f64, f64); 4] = [(1.0, 1.0), (100.0, 100.0), (0.0, 1.0), (-100.0, 100.0)];

    fn scaled_doc(dimscale: f64) -> CadDocument {
        let mut doc = CadDocument::new();
        let mut style = doc.dim_styles.get("Standard").unwrap().clone();
        style.handle = doc.allocate_handle();
        style.name = "Scaled".into();
        style.dimtxt = TEXT_HEIGHT;
        style.dimgap = TEXT_GAP;
        style.dimscale = dimscale;
        doc.dim_styles.add(style).unwrap();
        doc
    }

    fn place(doc: &mut CadDocument, mut spec: Value) -> Handle {
        spec["type"] = json!("dimension");
        spec["layer"] = json!("0");
        spec["style"] = json!("Scaled");
        super::super::batch::Batch::new().add(doc, spec, 0).unwrap()
    }

    /// The stored middle of the text, after checking that the drawn text sits
    /// there and has the height `height`.
    fn text_middle(doc: &CadDocument, h: Handle, height: f64) -> [f64; 2] {
        let Some(EntityType::Dimension(dim)) = doc.get_entity(h) else {
            panic!("expected a dimension");
        };
        let base = dim.base();
        let at = base.text_middle_point;
        let block = doc.block_records.get(&base.block_name).unwrap();
        let text = block
            .entity_handles
            .iter()
            .find_map(|&id| match doc.get_entity(id) {
                Some(EntityType::MText(t)) => Some(t),
                _ => None,
            })
            .unwrap();
        assert!((text.height - height).abs() < 1e-9, "drawn height {}", text.height);
        assert!((text.insertion_point - at).length() < 1e-9);
        [at.x, at.y]
    }

    fn assert_near(actual: [f64; 2], expected: [f64; 2], case: &str) {
        assert!(
            (actual[0] - expected[0]).abs() < 1e-6 && (actual[1] - expected[1]).abs() < 1e-6,
            "{case}: text middle at {actual:?}, expected {expected:?}"
        );
    }

    #[test]
    fn new_dimension_text_clears_the_line_by_the_scaled_height() {
        let diagonal = std::f64::consts::FRAC_1_SQRT_2;
        // Point on the dimension line, then the direction to the text
        // multiplied by the number of text heights and of text gaps.
        let cases = [
            (
                json!({"mode": "linear", "axis": "x", "from": [0, 0], "to": [5000, 0], "offset": 1000}),
                [2500.0, 1000.0],
                [0.0, 1.0],
                [0.0, 0.0],
            ),
            (
                json!({"mode": "linear", "axis": "y", "from": [0, 0], "to": [0, 5000], "offset": 1000}),
                [1000.0, 2500.0],
                [2.0, 0.0],
                [0.0, 0.0],
            ),
            (
                json!({"mode": "linear", "axis": "x", "from": [0, 0], "to": [5000, 0], "dim_line_point": [5000, 1000]}),
                [2500.0, 1000.0],
                [0.0, 1.2],
                [0.0, 0.0],
            ),
            (
                json!({"mode": "linear", "rotation_deg": 90, "from": [0, 0], "to": [0, 5000], "offset": -1000}),
                [1000.0, 2500.0],
                [1.2, 0.0],
                [0.0, 0.0],
            ),
            (
                json!({"mode": "aligned", "from": [0, 0], "to": [5000, 0], "offset": 1000}),
                [2500.0, 1000.0],
                [0.0, 1.0],
                [0.0, 0.0],
            ),
            (
                json!({"mode": "aligned", "from": [0, 0], "to": [5000, 0], "dim_line_point": [5000, -1000]}),
                [2500.0, -1000.0],
                [0.0, -1.0],
                [0.0, 0.0],
            ),
            (
                json!({"mode": "radius", "from": [0, 0], "to": [1000, 0], "offset": 500}),
                [1500.0, 0.0],
                [0.0, 1.0],
                [0.0, 0.0],
            ),
            (
                json!({"mode": "diameter", "from": [0, 0], "to": [1000, 0]}),
                [500.0, 0.0],
                [0.0, 1.0],
                [0.0, 0.0],
            ),
            (
                json!({"mode": "angular", "vertex": [0, 0], "from": [2000, 0], "to": [0, 2000], "offset": 1000}),
                [1000.0 * diagonal, 1000.0 * diagonal],
                [1.6 * diagonal, 1.6 * diagonal],
                [diagonal, diagonal],
            ),
        ];
        let mut wrong = Vec::new();
        for (dimscale, factor) in SCALES {
            for (spec, line, heights, gaps) in &cases {
                let mut doc = scaled_doc(dimscale);
                let h = place(&mut doc, spec.clone());
                let actual = text_middle(&doc, h, TEXT_HEIGHT * factor);
                let expected = [0, 1].map(|i| {
                    line[i] + (heights[i] * TEXT_HEIGHT + gaps[i] * TEXT_GAP) * factor
                });
                if (0..2).any(|i| (actual[i] - expected[i]).abs() >= 1e-6) {
                    wrong.push(format!(
                        "DIMSCALE {dimscale} {spec}: text middle at {actual:?}, expected {expected:?}"
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn moved_dimension_text_clears_the_line_by_the_scaled_height() {
        for (dimscale, factor) in SCALES {
            let height = TEXT_HEIGHT * factor;
            for (axis, to, expected) in [
                ("x", [5000, 0], [2500.0, 2000.0 + height]),
                ("y", [0, 5000], [2000.0 + 2.0 * height, 2500.0]),
            ] {
                let mut doc = scaled_doc(dimscale);
                let h = place(
                    &mut doc,
                    json!({"mode": "linear", "axis": axis, "from": [0, 0], "to": to, "offset": 1000}),
                );
                let mut batch = super::super::batch::Batch::new();
                update(&mut doc, &mut batch, h, None, Some(2000.0), None, None).unwrap();
                let case = format!("DIMSCALE {dimscale} axis {axis}");
                assert_near(text_middle(&doc, h, height), expected, &case);
            }
        }
    }

    #[test]
    fn given_text_middle_point_wins_over_the_scaled_height() {
        let mut doc = scaled_doc(100.0);
        let h = place(
            &mut doc,
            json!({"mode": "linear", "axis": "x", "from": [0, 0], "to": [5000, 0], "offset": 1000, "text_middle_point": [70, 80]}),
        );
        assert_near(text_middle(&doc, h, 250.0), [70.0, 80.0], "given point");
    }

    fn angular(doc: &CadDocument, h: Handle) -> DimensionAngular3Pt {
        match doc.get_entity(h) {
            Some(EntityType::Dimension(dim)) => match dim.as_ref() {
                Dimension::Angular3Pt(d) => d.clone(),
                other => panic!("expected a three-point angle, got {other:?}"),
            },
            _ => panic!("expected a dimension"),
        }
    }

    /// #1305: the arc point (DXF group 10) picks which of the two sectors
    /// between the rays is measured, the reflex one included; group 42, the
    /// text position and the drawn arc all follow that sector.
    #[test]
    fn angular_arc_point_picks_the_measured_sector_reflex_included() {
        use std::f64::consts::{PI, TAU};
        let at = |deg: f64| {
            let r = deg.to_radians();
            [100.0 * r.cos(), 100.0 * r.sin()]
        };
        let cases = [
            ("reflex", [0.0, 100.0], [100.0, 0.0], [-50.0, -50.0], 1.5 * PI),
            ("minor", [0.0, 100.0], [100.0, 0.0], [50.0, 50.0], 0.5 * PI),
            ("reflex, rays swapped", [100.0, 0.0], [0.0, 100.0], [-50.0, -50.0], 1.5 * PI),
            ("reflex across +X", at(350.0), at(20.0), at(180.0), 330f64.to_radians()),
            ("minor across +X", at(350.0), at(20.0), at(5.0), 30f64.to_radians()),
            ("near a full turn", at(0.0), at(1.0), at(180.0), 359f64.to_radians()),
            // An arc point on a ray: the sector counter-clockwise from
            // `from` to `to`, whichever ray it is on and however wide.
            ("on from, minor", [100.0, 0.0], [0.0, 100.0], [50.0, 0.0], 0.5 * PI),
            ("on to, minor", [100.0, 0.0], [0.0, 100.0], [0.0, 50.0], 0.5 * PI),
            ("on from, reflex", [0.0, 100.0], [100.0, 0.0], [0.0, 50.0], 1.5 * PI),
            ("on to, reflex", [0.0, 100.0], [100.0, 0.0], [50.0, 0.0], 1.5 * PI),
            ("on from, diagonal", [100.0, 100.0], [-100.0, 100.0], [30.0, 30.0], 0.5 * PI),
            ("on to, diagonal reflex", [-100.0, 100.0], [100.0, 100.0], [30.0, 30.0], 1.5 * PI),
        ];
        for (case, from, to, arc, sweep) in cases {
            let mut doc = scaled_doc(1.0);
            let h = place(
                &mut doc,
                json!({"mode": "angular", "vertex": [0, 0], "from": from, "to": to, "dim_line_point": arc}),
            );
            let d = angular(&doc, h);
            let v = d.angle_vertex;
            assert!((d.base.actual_measurement - sweep).abs() < 1e-12, "{case}: group 42 {}", d.base.actual_measurement);
            assert!((d.measurement_radians() - sweep).abs() < 1e-12, "{case}: acadrust measures {}", d.measurement_radians());
            assert_eq!([d.definition_point.x, d.definition_point.y], arc, "{case}: the arc point is kept");
            // First to second point counter-clockwise is the measured sector.
            let angle = |p: Vector3| (p.y - v.y).atan2(p.x - v.x);
            let ccw = (angle(d.second_point) - angle(d.first_point)).rem_euclid(TAU);
            assert!((ccw - sweep).abs() < 1e-12, "{case}: rays ordered over {ccw}");
            let inside = |p: Vector3| (angle(p) - angle(d.first_point)).rem_euclid(TAU) < sweep;
            assert!(inside(d.base.text_middle_point), "{case}: text outside the sector");
            let block = doc.block_records.get(&d.base.block_name).unwrap();
            let arcs: Vec<_> = block
                .entity_handles
                .iter()
                .filter_map(|&id| match doc.get_entity(id) {
                    Some(EntityType::Arc(a)) => Some(a.clone()),
                    _ => None,
                })
                .collect();
            assert!(!arcs.is_empty(), "{case}: no arc drawn");
            // The block's text says the measured sector too: 270, not 90.
            let texts: Vec<String> = block
                .entity_handles
                .iter()
                .filter_map(|&id| match doc.get_entity(id) {
                    Some(EntityType::MText(t)) => Some(t.value.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(texts.len(), 1, "{case}: {texts:?}");
            let said: f64 = texts[0]
                .trim_start_matches("\\A1;")
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect::<String>()
                .parse()
                .unwrap_or_else(|_| panic!("{case}: no figure in {texts:?}"));
            assert!((said - sweep.to_degrees()).abs() < 1e-9, "{case}: the text says {texts:?}");
            for a in arcs {
                let mid = (a.start_angle + (a.end_angle - a.start_angle).rem_euclid(TAU) * 0.5)
                    .rem_euclid(TAU);
                let p = a.center + Vector3::new(mid.cos(), mid.sin(), 0.0) * a.radius;
                assert!(inside(p), "{case}: arc {:?} drawn outside the sector", (a.start_angle, a.end_angle));
            }
        }
    }

    /// Without an arc point the arc keeps to the smaller sector at `offset`.
    #[test]
    fn angular_offset_alone_still_measures_the_smaller_sector() {
        let mut doc = scaled_doc(1.0);
        let h = place(
            &mut doc,
            json!({"mode": "angular", "vertex": [0, 0], "from": [0, 10], "to": [10, 0], "offset": 5}),
        );
        let d = angular(&doc, h);
        let r = 5.0 * std::f64::consts::FRAC_1_SQRT_2;
        assert!((d.base.actual_measurement - std::f64::consts::FRAC_PI_2).abs() < 1e-12);
        assert!((d.definition_point - Vector3::new(r, r, 0.0)).length() < 1e-12);
    }

    #[test]
    fn angular_arc_point_on_the_vertex_or_collinear_rays_are_refused() {
        let refused = |spec: Value| {
            let mut doc = scaled_doc(1.0);
            let mut spec = spec;
            spec["type"] = json!("dimension");
            spec["layer"] = json!("0");
            spec["style"] = json!("Scaled");
            let err = super::super::batch::Batch::new().add(&mut doc, spec.clone(), 0);
            assert!(err.is_err(), "{spec} was accepted");
            format!("{:?}", err.err().unwrap())
        };
        let msg = refused(json!({"mode": "angular", "vertex": [0, 0], "from": [0, 10], "to": [10, 0], "dim_line_point": [0, 0]}));
        assert!(msg.contains("must not be the vertex"), "{msg}");
        for to in [[0, -10], [0, 20]] {
            let msg = refused(json!({"mode": "angular", "vertex": [0, 0], "from": [0, 10], "to": to, "dim_line_point": [-5, -5]}));
            assert!(msg.contains("non-collinear"), "{msg}");
        }
        let msg = refused(json!({"mode": "angular", "vertex": [0, 0], "from": [0, 10], "to": [10, 0]}));
        assert!(msg.contains("positive arc radius offset"), "{msg}");
        let msg = refused(json!({"mode": "angular", "vertex": [0, 0], "from": [0, 10], "to": [10, 0], "dim_line_point": [f64::MAX, 1.0e308]}));
        assert!(msg.contains("must be finite"), "{msg}");
        let msg = refused(json!({"mode": "radius", "from": [0, 0], "to": [10, 0], "dim_line_point": [5, 5]}));
        assert!(msg.contains("linear, aligned and angular"), "{msg}");
    }
    #[test]
    fn dimension_scale_matches_native_zero_and_nonfinite_defaults() {
        let mut style = CadDocument::new().dim_styles.get("Standard").unwrap().clone();
        for (raw, expected) in [
            (0.0, 1.0),
            (-0.0, 1.0),
            (f64::NAN, 1.0),
            (f64::INFINITY, 1.0),
            (f64::NEG_INFINITY, 1.0),
            (-2.5, 2.5),
            (2.5, 2.5),
        ] {
            style.dimscale = raw;
            assert_eq!(dimension_scale(&style), expected, "DIMSCALE {raw:?}");
        }
    }

    #[test]
    fn based_on_dimension_styles_inherit_explicit_fields_and_ordered_references() {
        let mut doc = CadDocument::new();
        let mut source = doc.dim_styles.get("Standard").unwrap().clone();
        source.handle = doc.allocate_handle();
        source.name = "Architectural".into();
        source.dimscale = 80.0;
        source.dimtxt = 0.125;
        source.dimasz = 1.75;
        source.dimexe = 0.5;
        source.dimexo = 0.25;
        source.dimgap = 0.125;
        source.dimdec = 5;
        source.dimadec = 4;
        doc.dim_styles.add(source.clone()).unwrap();

        let derived = super::super::schema::Style {
            name: "Readable".into(),
            based_on: Some("Architectural".into()),
            scale: None,
            text_height: Some(10.0),
            arrow_size: None,
            arrow_type: None,
            extension_offset: None,
            extension_length: None,
            text_gap: None,
            decimals: None,
        };
        styles(&mut doc, vec![derived]).unwrap();
        let readable = doc.dim_styles.get("Readable").unwrap();
        assert_eq!(readable.dimscale, 80.0);
        assert_eq!(readable.dimtxt, 10.0);
        assert_eq!(readable.dimasz, source.dimasz);
        assert_eq!(readable.dimexe, source.dimexe);
        assert_eq!(readable.dimexo, source.dimexo);
        assert_eq!(readable.dimgap, source.dimgap);
        assert_eq!(readable.dimadec, source.dimadec);

        let ordered = super::super::schema::Style {
            name: "Readable 2x".into(),
            based_on: Some("Readable".into()),
            scale: Some(2.0),
            text_height: None,
            arrow_size: None,
            arrow_type: None,
            extension_offset: None,
            extension_length: None,
            text_gap: None,
            decimals: None,
        };
        styles(&mut doc, vec![ordered]).unwrap();
        let doubled = doc.dim_styles.get("Readable 2x").unwrap();
        assert_eq!(doubled.dimscale, 2.0);
        assert_eq!(doubled.dimtxt, 10.0);

        let missing = super::super::schema::Style {
            name: "Missing".into(),
            based_on: Some("DoesNotExist".into()),
            scale: None,
            text_height: None,
            arrow_size: None,
            arrow_type: None,
            extension_offset: None,
            extension_length: None,
            text_gap: None,
            decimals: None,
        };
        assert!(styles(&mut doc, vec![missing]).is_err());

        let legacy_missing_height = super::super::schema::Style {
            name: "Legacy Missing Height".into(),
            based_on: None,
            scale: None,
            text_height: None,
            arrow_size: None,
            arrow_type: None,
            extension_offset: None,
            extension_length: None,
            text_gap: None,
            decimals: None,
        };
        assert!(styles(&mut doc, vec![legacy_missing_height]).is_err());

        let mut tick_parent = doc.dim_styles.get("Standard").unwrap().clone();
        tick_parent.handle = doc.allocate_handle();
        tick_parent.name = "TickBase".into();
        tick_parent.dimasz = 2.0;
        tick_parent.dimtsz = 2.0;
        doc.dim_styles.add(tick_parent).unwrap();
        let tick_child = super::super::schema::Style {
            name: "TickChild".into(),
            based_on: Some("TickBase".into()),
            scale: None,
            text_height: None,
            arrow_size: Some(4.5),
            arrow_type: None,
            extension_offset: None,
            extension_length: None,
            text_gap: None,
            decimals: None,
        };
        styles(&mut doc, vec![tick_child]).unwrap();
        let child = doc.dim_styles.get("TickChild").unwrap();
        assert_eq!(child.dimasz, 4.5);
        assert_eq!(child.dimtsz, 4.5);
    }

}
