use super::{
    entities::{block_record, point},
    path::Path,
    schema::{Axis, DimensionMode, Point},
    snap::coords,
};
use acadrust::{
    entities::{
        Arc, Dimension, DimensionAligned, DimensionAngular3Pt, DimensionDiameter, DimensionLinear,
        DimensionRadius, Solid,
    },
    CadDocument, EntityType, Handle, Vector3,
};
use serde_json::{json, Value};

pub(super) struct DimensionPlacement {
    pub offset: Option<f64>,
    pub rotation_deg: Option<f64>,
    pub dim_line_point: Option<Point>,
    pub text_middle_point: Option<Point>,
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
        let (a, b) = match obj["mode"].as_str() {
            Some("aligned") if !path.closed => (s.chord.p0, s.chord.p1),
            Some("radius" | "diameter") => {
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

pub(super) fn dimension(
    doc: &mut CadDocument,
    mode: DimensionMode,
    vertex: Option<Point>,
    from: Point,
    to: Point,
    axis: Option<Axis>,
    placement: DimensionPlacement,
    index: usize,
    layer: &str,
    style: &str,
    text_override: Option<String>,
) -> Result<EntityType, String> {
    let a = point(from);
    let b = point(to);
    let style = doc.dim_styles.get(style).ok_or("missing dimension style")?;
    let height = style.dimtxt;
    if vertex.is_some() != matches!(mode, DimensionMode::Angular) {
        return Err("only angular dimensions require vertex".into());
    }
    if a == b {
        return Err("coincident dimension points".into());
    }
    let is_rotated = matches!(mode, DimensionMode::Rotated);
    if !is_rotated
        && (placement.rotation_deg.is_some()
            || placement.dim_line_point.is_some()
            || placement.text_middle_point.is_some())
    {
        return Err("rotation_deg, dim_line_point and text_middle_point require mode rotated".into());
    }
    let mut dim = match (mode, axis, placement.offset) {
        (DimensionMode::Rotated, None, None) => rotated_linear(a, b, &placement)?,
        (DimensionMode::Rotated, _, _) => {
            return Err("rotated dimensions do not accept axis or offset".into());
        }
        (DimensionMode::Angular, None, Some(offset)) => {
            let v = point(vertex.ok_or("missing angle vertex")?);
            if a == v || b == v || offset <= 0. {
                return Err("angular requires nonzero rays and positive arc radius offset".into());
            }
            let (u, w) = ((a - v).normalize(), (b - v).normalize());
            let cross = u.cross(&w).z;
            if cross.abs() <= super::path::EPS {
                return Err("angular requires non-collinear rays".into());
            }
            // Order the rays CCW around the minor sector, including the +X seam.
            let mut d = if cross > 0. {
                DimensionAngular3Pt::new(v, a, b)
            } else {
                DimensionAngular3Pt::new(v, b, a)
            };
            let bisector = (u + w).normalize();
            d.definition_point = v + bisector * offset;
            d.base.text_middle_point = v + bisector * (offset + height * 1.6 + style.dimgap);
            d.base.actual_measurement = d.measurement_radians();
            if !(d.base.actual_measurement > 0. && d.base.actual_measurement < std::f64::consts::PI)
            {
                return Err("invalid angular sector".into());
            }
            Dimension::Angular3Pt(d)
        }
        (DimensionMode::Linear, Some(axis), Some(offset)) => linear(from, to, axis, offset, height)?,
        (DimensionMode::Aligned, None, Some(offset)) => {
            if offset == 0. {
                return Err("aligned requires nonzero offset".into());
            }
            let mut d = DimensionAligned::new(a, b);
            d.set_offset(offset);
            let normal = (d.definition_point - b).normalize();
            d.base.text_middle_point = (a + b) * 0.5 + normal * (offset.abs() + height);
            Dimension::Aligned(d)
        }
        (DimensionMode::Radius | DimensionMode::Diameter, None, Some(offset)) => {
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
        (_, _, None) => return Err("dimension requires offset".into()),
        _ => return Err("axis is required only for linear dimensions".into()),
    };
    let base = dim.base_mut();
    base.text_user_positioned = !is_rotated || placement.text_middle_point.is_some();
    base.style_name = style.name.clone();
    base.common.layer = layer.into();
    if let Some(text) = text_override {
        super::properties::check_text(&text)?;
        base.set_text_override(Some(text));
    }
    base.block_name = format!("*D{index}");
    let owner = block_record(doc, &base.block_name, true)?;
    let entity = EntityType::Dimension(Box::new(dim));
    let parts = graphics(doc, &entity);
    if parts.is_empty() {
        return Err("failed to generate dimension graphics".into());
    }
    for mut part in parts {
        part.common_mut().owner_handle = owner;
        doc.add_entity(part).map_err(|e| e.to_string())?;
    }
    Ok(entity)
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

fn rotated_linear(
    a: Vector3,
    b: Vector3,
    placement: &DimensionPlacement,
) -> Result<Dimension, String> {
    let degrees = placement
        .rotation_deg
        .filter(|angle| angle.is_finite())
        .ok_or("rotated dimensions require finite rotation_deg")?
        .rem_euclid(360.);
    // Floating-point remainder can round a tiny negative input to 360.
    let rotation = if degrees > 0. && degrees < 360. {
        degrees.to_radians()
    } else {
        0.
    };
    let line = point(
        placement
            .dim_line_point
            .ok_or("rotated dimensions require dim_line_point")?,
    );
    let direction = Vector3::new(rotation.cos(), rotation.sin(), 0.);
    let delta = b - a;
    let span = delta.x.hypot(delta.y);
    let width = delta.dot(&direction);
    // Perpendicular witnesses can have a tiny nonzero dot product from trig roundoff.
    if !span.is_finite() || !width.is_finite() || width.abs() <= 8. * f64::EPSILON * span {
        return Err("rotated dimension needs a nonzero witness projection".into());
    }
    let project = |p: Vector3| line + direction * (p - line).dot(&direction);
    let (first, second) = (project(a), project(b));
    let text = placement
        .text_middle_point
        .map(point)
        .unwrap_or(first * 0.5 + second * 0.5);
    if first == second
        || ![first.x, first.y, second.x, second.y, text.x, text.y]
            .into_iter()
            .all(f64::is_finite)
    {
        return Err("rotated dimension geometry cannot be represented".into());
    }
    let mut dim = DimensionLinear::rotated(a, b, rotation);
    dim.definition_point = line;
    dim.base.text_middle_point = text;
    Ok(Dimension::Linear(dim))
}

// The native exploder provides witnesses and formatted text, but omits
// radial heads and ignores DIMTSZ when building the cached display block.
fn graphics(doc: &mut CadDocument, e: &EntityType) -> Vec<EntityType> {
    let mut parts = doc.explode_entity(e);
    let EntityType::Dimension(dim) = e else {
        return parts;
    };
    let base = dim.base();
    let Some(style) = doc.dim_styles.get(&base.style_name) else {
        return parts;
    };
    let size = style.dimasz * style.dimscale;
    let tick = style.dimtsz * style.dimscale;
    let head = |tip: Vector3, toward: Vector3| {
        let u = (toward - tip).normalize() * size;
        let v = Vector3::new(-u.y, u.x, 0.) * (1. / 6.);
        EntityType::Solid(Solid::triangle(tip, tip + u + v, tip + u - v))
    };
    if let Dimension::Angular3Pt(d) = dim.as_ref() {
        // The upstream exploder emits both rays but not the measured arc.
        let v = d.angle_vertex;
        let radius = (d.definition_point - v).length();
        let u = (d.first_point - v).normalize();
        let w = (d.second_point - v).normalize();
        let angle = |a: Vector3| a.y.atan2(a.x).rem_euclid(std::f64::consts::TAU);
        for p in &mut parts {
            if let EntityType::MText(t) = p {
                if matches!(base.text_override(), None | Some("<>")) {
                    t.value.push('\u{b0}');
                }
            }
        }
        parts.push(EntityType::Arc(Arc::from_center_radius_angles(
            v,
            radius,
            angle(u),
            angle(w),
        )));
        for (dir, sign, ray) in [(u, 1., d.first_point), (w, -1., d.second_point)] {
            let tip = v + dir * radius;
            if (ray - v).length() < radius {
                parts.push(EntityType::Line(acadrust::Line::from_points(ray, tip)))
            }
            parts.push(head(
                tip,
                tip + Vector3::new(-dir.y, dir.x, 0.) * (sign * radius),
            ));
        }
    }
    let radial = match dim.as_ref() {
        Dimension::Radius(d) => Some((d.angle_vertex, d.definition_point, d.leader_length, "R")),
        Dimension::Diameter(d) => Some((
            d.definition_point,
            d.angle_vertex,
            d.leader_length,
            "\u{00d8}",
        )),
        _ => None,
    };
    if let Some((a, b, extra, prefix)) = radial {
        if base.text_override().is_none() {
            for part in &mut parts {
                if let EntityType::MText(t) = part {
                    t.value = t.value.replacen("\\A1;", &format!("\\A1;{prefix}"), 1);
                }
            }
        }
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
    parts
}

pub(super) fn styles(
    doc: &mut CadDocument,
    styles: Vec<super::schema::Style>,
) -> Result<(), String> {
    use super::entities::{positive, valid_name};
    for s in styles {
        if !valid_name(&s.name)
            || doc.dim_styles.contains(&s.name)
            || !(0..=8).contains(&s.decimals.unwrap_or(3))
        {
            return Err("invalid dimension style name or decimals".into());
        }
        let mut style = doc
            .dim_styles
            .get("Standard")
            .ok_or("missing Standard")?
            .clone();
        style.handle = doc.allocate_handle();
        style.name = s.name;
        let h = positive(s.text_height, "text_height")?;
        style.dimtxt = h;
        style.dimasz = positive(s.arrow_size.unwrap_or(h * 0.7), "arrow_size")?;
        style.dimdec = s.decimals.unwrap_or(3);
        style.dimadec = style.dimdec;
        style.dimtsz = match s.arrow_type.as_deref() {
            Some("architectural_tick") => style.dimasz,
            None | Some("closed_filled") => 0.,
            _ => return Err("invalid arrow_type".into()),
        };
        style.dimexe = s.extension_length.unwrap_or(h * 0.5);
        style.dimexo = s.extension_offset.unwrap_or(h * 0.25);
        style.dimgap = s.text_gap.unwrap_or(style.dimgap);
        if style.dimexe < 0. || style.dimexo < 0. || style.dimgap < 0. {
            return Err("negative dimension style spacing".into());
        }
        doc.dim_styles.add(style).map_err(|e| e.to_string())?;
    }
    Ok(())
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
    let Dimension::Linear(d) = dim.as_mut() else {
        return Err("expected linear dimension".into());
    };
    let c = &d.base.common;
    if c.owner_handle
        != doc
            .block_records
            .get("*Model_Space")
            .ok_or("missing model")?
            .handle
        || doc.layers.get(&c.layer).is_none_or(|l| l.is_locked())
        || c.xdictionary_handle.is_some()
        || !c.reactors.is_empty()
        || d.base.normal != Vector3::UNIT_Z
        || d.first_point.z != 0.
        || d.second_point.z != 0.
    {
        return Err("expected independent XY model dimension".into());
    }
    let name = &d.base.block_name;
    let b = doc
        .block_records
        .get(name)
        .filter(|b| b.is_anonymous() && name.starts_with("*D"))
        .ok_or("missing private display block")?;
    if doc.entities().any(|e| match e {
        EntityType::Dimension(other) => {
            other.base().common.handle != h && other.base().block_name.eq_ignore_ascii_case(name)
        }
        _ => cad_kernel::as_insert(e).is_some_and(|v| v.block_name.eq_ignore_ascii_case(name)),
    }) {
        return Err("shared dimension block".into());
    }
    let ids = b.entity_handles.clone();
    if let Some(s) = text {
        super::properties::check_text(&s)?;
        d.base.set_text_override(Some(s));
    }
    if offset.is_some() || from.is_some() || to.is_some() {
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
        let height = doc
            .dim_styles
            .get(&d.base.style_name)
            .ok_or("unknown dimension style")?
            .dimtxt;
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
    }
    // acadrust explodes an existing *D block verbatim. Regenerate both
    // graphics sets from their witnesses and style, not that cached block.
    let mut regenerate = |e: &EntityType| {
        let mut detached = e.clone();
        if let EntityType::Dimension(dim) = &mut detached {
            dim.base_mut().block_name.clear();
        }
        graphics(doc, &detached)
    };
    let old = regenerate(&src);
    let parts = regenerate(&next);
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
