//! Ordinate, arc length and jogged radius dimensions. The pinned exploder draws
//! none of their linework as AutoCAD does, so only its formatted text is kept.
use super::{
    dimensions::{finish, label_content, Finish},
    entities::point,
    schema::{Axis, DimensionMode, Point, Shape},
};
use crate::CadError;
use acadrust::{
    classes::{DxfClass, ProxyFlags},
    entities::{
        Arc, AttachmentPoint, Dimension, DimensionArc, DimensionLargeRadial, DimensionOrdinate,
        MText, Solid,
    },
    tables::DimStyle,
    xdata::{ExtendedData, ExtendedDataRecord, XDataValue},
    CadDocument, DxfVersion, EntityType, Line, Vector3,
};
use std::f64::consts::{FRAC_PI_4, TAU};

/// The jog angles AutoCAD takes for DIMJOGANG, in degrees.
const JOG_ANGLE_DEG: std::ops::RangeInclusive<f64> = 5.0..=90.0;
/// Width of a figure in text heights. It only places the stored middle of
/// ordinate text, which is drawn from its near end.
const FIGURE_WIDTH: f64 = 0.6;
/// How far past its arc the text of an arc length stands, in text heights, as
/// the angular dimension places its own.
const ARC_TEXT_LIFT: f64 = 1.6;
/// DXF group of DIMJOGANG in a `DSTYLE` override.
const DIMJOGANG: i16 = 50;
/// AutoCAD's proxy flags of the two dimension classes: erasing allowed, no
/// proxy warning.
const DIMENSION_PROXY_FLAGS: ProxyFlags = ProxyFlags(1025);

/// The fields of a `dimension` request that the modes here read.
pub(super) struct Request {
    pub mode: DimensionMode,
    pub from: Point,
    pub to: Point,
    pub vertex: Option<Point>,
    pub axis: Option<Axis>,
    pub offset: f64,
    pub rotation_deg: Option<f64>,
    pub dim_line_point: Option<Point>,
    pub ext_line_rotation_deg: Option<f64>,
    pub datum: Option<Point>,
    pub center_override: Option<Point>,
    pub jog_at: Option<Point>,
    pub jog_angle_deg: Option<f64>,
}

/// Sizes of a dimension style on the drawing.
pub(super) struct Sizes {
    pub height: f64,
    pub gap: f64,
    pub arrow: f64,
    pub tick: f64,
}

impl Sizes {
    pub(super) fn of(style: &DimStyle) -> Self {
        let scale = super::dimensions::dimension_scale(style);
        Self {
            height: style.dimtxt * scale,
            gap: style.dimgap * scale,
            arrow: style.dimasz * scale,
            tick: style.dimtsz * scale,
        }
    }
}

fn finite(value: Option<Point>, name: &str) -> Result<(), CadError> {
    match value {
        Some(p) if !p.iter().all(|v| v.is_finite()) => Err(CadError::invalid_args(format!("{name} must be finite"))),
        _ => Ok(()),
    }
}

/// Refuse the fields that another mode owns.
fn check(r: &Request) -> Result<(), CadError> {
    let ordinate = matches!(r.mode, DimensionMode::Ordinate);
    let arc = matches!(r.mode, DimensionMode::ArcLength);
    let jogged = matches!(r.mode, DimensionMode::JoggedRadius);
    for (given, allowed, name) in [
        (r.vertex.is_some(), arc, "vertex"),
        (r.axis.is_some(), ordinate, "axis"),
        (r.offset != 0., arc, "offset"),
        (r.datum.is_some(), ordinate, "datum"),
        (r.center_override.is_some(), jogged, "center_override"),
        (r.jog_at.is_some(), jogged, "jog_at"),
        (r.jog_angle_deg.is_some(), jogged, "jog_angle_deg"),
    ] {
        if given && !allowed {
            return Err(CadError::invalid_args(format!("{name} is not supported for this dimension mode")));
        }
    }
    for (value, name) in [
        (Some(r.from), "from"),
        (Some(r.to), "to"),
        (r.vertex, "vertex"),
        (r.datum, "datum"),
        (r.center_override, "center_override"),
        (r.jog_at, "jog_at"),
    ] {
        finite(value, name)?;
    }
    Ok(())
}

/// The entity of a `dimension` request, with its `*D` block.
pub(super) fn entity(
    doc: &mut CadDocument,
    shape: Shape,
    layer: &str,
    index: usize,
) -> Result<EntityType, CadError> {
    let Shape::Dimension {
        vertex,
        text_override,
        mode,
        style,
        from,
        to,
        axis,
        rotation_deg,
        dim_line_point,
        text_middle_point,
        ext_line_rotation_deg,
        offset,
        datum,
        center_override,
        jog_at,
        jog_angle_deg,
    } = shape
    else {
        return Err(CadError::invalid_args("expected dimension"));
    };
    let style = style.as_deref().unwrap_or("Standard");
    let request = Request {
        mode,
        from,
        to,
        vertex,
        axis,
        offset,
        rotation_deg,
        dim_line_point,
        ext_line_rotation_deg,
        datum,
        center_override,
        jog_at,
        jog_angle_deg,
    };
    let place = Finish { index, layer, style, text_override, text_middle_point };
    if matches!(
        mode,
        DimensionMode::Ordinate | DimensionMode::ArcLength | DimensionMode::JoggedRadius
    ) {
        return build(doc, &request, place);
    }
    if datum.is_some() || center_override.is_some() || jog_angle_deg.is_some() {
        return Err(CadError::invalid_args(
            "datum, center_override and jog_angle_deg are not supported for this dimension mode",
        ));
    }
    super::dimensions::dimension(doc, &request, place).map_err(CadError::invalid_args)
}

fn build(
    doc: &mut CadDocument,
    r: &Request,
    place: Finish<'_>,
) -> Result<EntityType, CadError> {
    check(r)?;
    if r.rotation_deg.is_some() || r.dim_line_point.is_some() || r.ext_line_rotation_deg.is_some() {
        return Err(CadError::invalid_args(
            "rotation_deg and ext_line_rotation_deg are for linear dimensions, dim_line_point for linear, aligned and angular dimensions",
        ));
    }
    // Both classes are new in AutoCAD 2004.
    if matches!(r.mode, DimensionMode::ArcLength | DimensionMode::JoggedRadius)
        && doc.version < DxfVersion::AC1018
    {
        return Err(CadError::invalid_args(format!(
            "an arc_length or jogged_radius dimension requires AC1018 (2004)+ (target version is {})",
            super::document::format_dwg_version(doc.version)
        )));
    }
    let style = doc.dim_styles.get(place.style).ok_or_else(|| CadError::invalid_args("missing dimension style"))?;
    let sizes = Sizes::of(style);
    let mut dim = match r.mode {
        DimensionMode::Ordinate => ordinate(r, &sizes)?,
        DimensionMode::ArcLength => arc_length(r, &sizes)?,
        DimensionMode::JoggedRadius => jogged(r, style, &sizes)?,
        _ => return Err(CadError::invalid_args("unsupported dimension mode")),
    };
    let value = dim.measurement();
    if !value.is_finite() {
        return Err(CadError::invalid_args("dimension measurement is not finite"));
    }
    dim.base_mut().actual_measurement = value;
    let definition = dim.definition_point();
    dim.set_definition_point(definition);
    match &dim {
        Dimension::Arc(_) => register_class(doc, "ARC_DIMENSION", "AcDbArcDimension"),
        Dimension::LargeRadial(_) => {
            register_class(doc, "LARGE_RADIAL_DIMENSION", "AcDbRadialDimensionLarge")
        }
        _ => {}
    }
    finish(doc, dim, place)
}

/// Give the class record AutoCAD's proxy flags; a record with flags keeps them.
fn register_class(doc: &mut CadDocument, name: &str, cpp: &str) {
    if let Some(class) = doc.classes.get_mut_by_name(name) {
        if class.proxy_flags == ProxyFlags::NONE {
            class.proxy_flags = DIMENSION_PROXY_FLAGS;
        }
        return;
    }
    let mut class = DxfClass::new_entity(name, cpp);
    class.proxy_flags = DIMENSION_PROXY_FLAGS;
    doc.classes.add_or_update(class);
}

/// The direction an ordinate leader runs in and how far it goes that way.
fn ordinate_run(d: &DimensionOrdinate) -> (Vector3, f64) {
    let delta = d.leader_endpoint - d.feature_location;
    let (axis, along) = if d.is_ordinate_type_x {
        (Vector3::UNIT_Y, delta.y)
    } else {
        (Vector3::UNIT_X, delta.x)
    };
    (axis * along.signum(), along.abs())
}

fn ordinate(r: &Request, sizes: &Sizes) -> Result<Dimension, CadError> {
    let is_x = match r.axis {
        Some(Axis::X) => true,
        Some(Axis::Y) => false,
        None => return Err(CadError::invalid_args("ordinate dimension requires axis")),
    };
    if r.from == r.to {
        return Err(CadError::invalid_args("coincident dimension points"));
    }
    let mut d = DimensionOrdinate::new(point(r.from), point(r.to), is_x);
    d.definition_point = point(r.datum.unwrap_or_default());
    let (run, length) = ordinate_run(&d);
    if length == 0. {
        return Err(CadError::invalid_args("ordinate leader must run away from the point: along y for axis x, along x for axis y"));
    }
    d.base.text_middle_point = d.leader_endpoint + run * (sizes.gap + sizes.height);
    Ok(Dimension::Ordinate(d))
}

fn angle_of(v: Vector3) -> f64 {
    v.y.atan2(v.x).rem_euclid(TAU)
}

fn polar(angle: f64) -> Vector3 {
    Vector3::new(angle.cos(), angle.sin(), 0.)
}

/// `from` starts the arc and `to` gives its end angle, counter-clockwise.
fn arc_length(r: &Request, sizes: &Sizes) -> Result<Dimension, CadError> {
    let center = point(r.vertex.ok_or_else(|| CadError::invalid_args("arc_length requires vertex, the arc center"))?);
    let (first, toward) = (point(r.from) - center, point(r.to) - center);
    let radius = first.length();
    if !(radius.is_finite() && radius > 0. && toward.length() > 0.) {
        return Err(CadError::invalid_args("arc_length requires a positive radius"));
    }
    let (start, end) = (angle_of(first), angle_of(toward));
    let sweep = (end - start).rem_euclid(TAU);
    if sweep <= super::path::EPS || TAU - sweep <= super::path::EPS {
        return Err(CadError::invalid_args("coincident dimension points"));
    }
    if r.offset == 0. || !r.offset.is_finite() {
        return Err(CadError::invalid_args("arc_length requires nonzero offset"));
    }
    let mut d = DimensionArc {
        center_point: center,
        first_extension_point: point(r.from),
        second_extension_point: center + polar(end) * radius,
        arc_start_parameter: start,
        arc_end_parameter: end,
        ..DimensionArc::default()
    };
    if radius + r.offset <= 0. {
        return Err(CadError::invalid_args("arc_length offset reaches past the arc center"));
    }
    let bisector = polar(start + sweep * 0.5);
    let dim_radius = radius + r.offset;
    d.definition_point = center + bisector * dim_radius;
    if extension_ends(&d, dim_radius).is_none() {
        return Err(CadError::invalid_args(
            "arc_length offset: the dimension arc never reaches the extension lines",
        ));
    }
    d.base.text_middle_point =
        center + bisector * (dim_radius + sizes.height * ARC_TEXT_LIFT + sizes.gap);
    Ok(Dimension::Arc(d))
}

/// Where the extension lines meet the dimension arc, which is concentric with
/// the measured one. Under a quarter turn they run parallel to the bisector,
/// from a quarter turn on along the radii. `None` when they never meet it.
fn extension_ends(d: &DimensionArc, radius: f64) -> Option<[Vector3; 2]> {
    let (start, end) = (d.arc_start_parameter, d.arc_end_parameter);
    let sweep = (end - start).rem_euclid(TAU);
    let center = d.center_point;
    if sweep >= std::f64::consts::FRAC_PI_2 {
        return Some([start, end].map(|angle| center + polar(angle) * radius));
    }
    let bisector = polar(start + sweep * 0.5);
    let meet = |from: Vector3| {
        let p = from - center;
        let along = p.dot(&bisector);
        // `radius² - perp²`: the difference of the large squares has no digits left.
        let perp = (p.x * bisector.y - p.y * bisector.x).abs();
        let square = (radius - perp) * (radius + perp);
        (square >= 0.).then(|| from + bisector * (square.sqrt() - along))
    };
    Some([meet(d.first_extension_point)?, meet(d.second_extension_point)?])
}

/// The direction that reads left to right, or upwards when vertical.
fn upright(v: Vector3) -> Vector3 {
    let backwards = if v.x.abs() <= super::path::EPS { v.y < 0. } else { v.x < 0. };
    if backwards {
        v * -1.
    } else {
        v
    }
}

/// The radial frame of a jogged radius: distance along the true radius from the
/// center, and offset across it.
struct Frame {
    center: Vector3,
    along: Vector3,
    across: Vector3,
}

impl Frame {
    fn of(center: Vector3, chord: Vector3) -> Self {
        let along = (chord - center).normalize();
        Self { center, along, across: Vector3::new(-along.y, along.x, 0.) }
    }
    fn coords(&self, p: Vector3) -> (f64, f64) {
        let v = p - self.center;
        (v.dot(&self.along), v.dot(&self.across))
    }
    fn at(&self, along: f64, across: f64) -> Vector3 {
        self.center + self.along * along + self.across * across
    }
}

fn jogged(r: &Request, style: &DimStyle, sizes: &Sizes) -> Result<Dimension, CadError> {
    let (center, chord) = (point(r.from), point(r.to));
    let radius = center.distance(&chord);
    if !(radius.is_finite() && radius > 0.) {
        return Err(CadError::invalid_args("jogged_radius requires a positive radius"));
    }
    let shown = point(r.center_override.ok_or_else(|| CadError::invalid_args("jogged_radius requires center_override"))?);
    let angle = r.jog_angle_deg.unwrap_or_else(|| style.dimjogang.to_degrees());
    if !JOG_ANGLE_DEG.contains(&angle) {
        return Err(CadError::invalid_args("jog_angle_deg must be between 5 and 90"));
    }
    let frame = Frame::of(center, chord);
    let (shown_along, shown_across) = frame.coords(shown);
    // Rounding grows with the coordinates, not only with the radius.
    let magnitude = [center, chord, shown]
        .iter()
        .fold(radius, |m, p| m.max(p.x.abs()).max(p.y.abs()));
    let slack = super::path::EPS * magnitude;
    if shown_across.abs() <= slack {
        return Err(CadError::invalid_args("center_override must lie off the radius line"));
    }
    let middle = r
        .jog_at
        .map_or((shown_along + radius) * 0.5, |p| frame.coords(point(p)).0);
    // As AutoCAD stores it: code 40 stays 0 and the angle overrides DIMJOGANG.
    let mut d = DimensionLargeRadial {
        definition_point: center,
        chord_point: chord,
        override_center: shown,
        jog_point: frame.at(middle, shown_across * 0.5),
        ..DimensionLargeRadial::default()
    };
    let angle = angle.to_radians();
    if (angle - style.dimjogang).abs() > super::path::EPS {
        set_dstyle_real(&mut d.base.common.extended_data, DIMJOGANG, angle);
    }
    // The jog lies between the arc point and the shown center, and the segment
    // at the arc point needs a length to carry its arrow.
    let [_, near_shown, near_chord, _] = jog_path(&d, angle);
    let between = shown_along.min(radius) - slack..=shown_along.max(radius) + slack;
    let (first, last) = (frame.coords(near_shown).0, frame.coords(near_chord).0);
    if !between.contains(&first) || !between.contains(&last) || (last - radius).abs() <= slack {
        return Err(CadError::invalid_args(
            "jog does not fit between center_override and the arc",
        ));
    }
    // The text reads along the radius, clear of the line.
    let text = (last + radius) * 0.5;
    let up = upright(frame.along);
    let lift = sizes.gap + sizes.height * 0.5;
    d.base.text_middle_point = frame.at(text, 0.) + Vector3::new(-up.y, up.x, 0.) * lift;
    Ok(Dimension::LargeRadial(d))
}

/// Set one (DIMSTYLE group, value) pair of the `ACAD` `DSTYLE` override,
/// keeping every other value of the record.
fn set_dstyle_real(data: &mut ExtendedData, code: i16, value: f64) {
    let mut record = data
        .remove_record("ACAD")
        .unwrap_or_else(|| ExtendedDataRecord::new("ACAD"));
    let values = &mut record.values;
    let is_dstyle = |v: &XDataValue| matches!(v, XDataValue::String(s) if s.eq_ignore_ascii_case("DSTYLE"));
    let group = values.iter().position(is_dstyle).map(|at| at + 2);
    let Some(first) = group.filter(|&first| first <= values.len()) else {
        values.extend([
            XDataValue::String("DSTYLE".into()),
            XDataValue::ControlString("{".into()),
            XDataValue::Integer16(code),
            XDataValue::Real(value),
            XDataValue::ControlString("}".into()),
        ]);
        data.add_record(record);
        return;
    };
    let mut at = first;
    while at + 1 < values.len() && !matches!(values[at], XDataValue::ControlString(_)) {
        if matches!(values[at], XDataValue::Integer16(c) if c == code) {
            values[at + 1] = XDataValue::Real(value);
            data.add_record(record);
            return;
        }
        at += 2;
    }
    let at = at.min(values.len());
    values.splice(at..at, [XDataValue::Integer16(code), XDataValue::Real(value)]);
    data.add_record(record);
}

/// The angle an existing jogged radius is drawn with, in radians: its own, else
/// the one of its style, else the 45 degrees of a new style. A value outside
/// what AutoCAD takes would give endless lines.
fn drawn_jog_angle(d: &DimensionLargeRadial, style: &DimStyle) -> f64 {
    let allowed = JOG_ANGLE_DEG.start().to_radians()..=JOG_ANGLE_DEG.end().to_radians();
    [d.jog_angle, style.dimjogang]
        .into_iter()
        .find(|angle| allowed.contains(angle))
        .unwrap_or(FRAC_PI_4)
}

/// Shown center, both corners of the jog, arc point.
fn jog_path(d: &DimensionLargeRadial, angle: f64) -> [Vector3; 4] {
    let frame = Frame::of(d.definition_point, d.chord_point);
    let (shown, across) = frame.coords(d.override_center);
    let middle = frame.coords(d.jog_point).0;
    // The corner next to the shown center is on the shown center's side.
    let toward = (shown - d.definition_point.distance(&d.chord_point)).signum();
    let half = across.abs() / angle.tan() * 0.5 * toward;
    [
        d.override_center,
        frame.at(middle + half, across),
        frame.at(middle - half, 0.),
        d.chord_point,
    ]
}

/// A closed filled arrowhead, or the oblique tick of the style; `None` for a
/// style that has neither.
fn head(tip: Vector3, toward: Vector3, sizes: &Sizes) -> Option<EntityType> {
    let u = (toward - tip).normalize();
    if sizes.tick > 0. {
        let v = Vector3::new(u.x - u.y, u.x + u.y, 0.)
            * (sizes.tick * std::f64::consts::FRAC_1_SQRT_2);
        return Some(EntityType::Line(Line::from_points(tip - v, tip + v)));
    }
    if sizes.arrow <= 0. {
        return None;
    }
    let u = u * sizes.arrow;
    let v = Vector3::new(-u.y, u.x, 0.) * (1. / 6.);
    Some(EntityType::Solid(Box::new(Solid::triangle(tip, tip + u + v, tip + u - v))))
}

fn segments(points: &[Vector3]) -> impl Iterator<Item = EntityType> + '_ {
    points
        .windows(2)
        .filter(|p| p[0].distance(&p[1]) > 0.)
        .map(|p| EntityType::Line(Line::from_points(p[0], p[1])))
}

fn arc_parts(d: &DimensionArc, style: &DimStyle, sizes: &Sizes) -> Option<Vec<EntityType>> {
    let center = d.center_point;
    let radius = d.definition_point.distance(&center);
    let [first, second] = extension_ends(d, radius)?;
    let scale = super::dimensions::dimension_scale(style);
    let mut parts = Vec::new();
    for (from, to, hidden) in [
        (d.first_extension_point, first, style.dimse1),
        (d.second_extension_point, second, style.dimse2),
    ] {
        let length = from.distance(&to);
        if !hidden && length > 0. {
            let run = (to - from).normalize();
            // A short line still reaches the arc.
            parts.extend(segments(&[
                from + run * (style.dimexo * scale).min(length),
                to + run * (style.dimexe * scale),
            ]));
        }
    }
    let (start, end) = (angle_of(first - center), angle_of(second - center));
    let mut arc = Arc::new();
    arc.center = center;
    arc.radius = radius;
    arc.start_angle = start;
    arc.end_angle = end;
    parts.push(EntityType::Arc(arc));
    // An arrow runs along the chord of its own length of the arc.
    let step = 2. * (sizes.arrow / (2. * radius)).min(1.).asin();
    parts.extend(head(center + polar(start) * radius, center + polar(start + step) * radius, sizes));
    parts.extend(head(center + polar(end) * radius, center + polar(end - step) * radius, sizes));
    Some(parts)
}

/// The exploder's formatted text of this dimension.
fn label(doc: &mut CadDocument, e: &EntityType) -> Option<Box<MText>> {
    doc.explode_entity(e).into_iter().find_map(|part| match part {
        EntityType::MText(t) => Some(t),
        _ => None,
    })
}

/// DIMARCSYM: 0 puts the arc symbol before the text, 1 above it, 2 none.
fn add_arc_symbol(text: &mut MText, symbol: i16) {
    let mark = match symbol {
        0 => "\\U+2312 ",
        1 => "\\U+2312\\P",
        _ => return,
    };
    let at = text.value.len() - label_content(&text.value).len();
    text.value.insert_str(at, mark);
}

/// Ordinate text reads along its leader, on from the leader's end.
fn place_ordinate_text(d: &DimensionOrdinate, text: &mut MText, sizes: &Sizes) {
    let (run, _) = ordinate_run(d);
    text.rotation = if d.is_ordinate_type_x { std::f64::consts::FRAC_PI_2 } else { 0. };
    if d.base.text_middle_point == d.leader_endpoint + run * (sizes.gap + sizes.height) {
        let forward = run.x + run.y > 0.;
        text.attachment_point = if forward {
            AttachmentPoint::MiddleLeft
        } else {
            AttachmentPoint::MiddleRight
        };
        text.insertion_point = d.leader_endpoint + run * sizes.gap;
    }
}

/// Store the middle of ordinate text where the drawn text has it.
pub(super) fn settle(e: &mut EntityType, sizes: &Sizes, parts: &[EntityType]) {
    let EntityType::Dimension(dim) = e else { return };
    let Dimension::Ordinate(d) = dim.as_mut() else { return };
    let (run, _) = ordinate_run(d);
    for part in parts {
        let EntityType::MText(t) = part else { continue };
        if t.attachment_point == AttachmentPoint::MiddleCenter {
            continue;
        }
        let figures = label_content(&t.value).chars().count() as f64;
        d.base.text_middle_point =
            t.insertion_point + run * (figures * sizes.height * FIGURE_WIDTH * 0.5);
    }
}

/// The linework, arrows and text of the modes here; `None` for other dimensions.
pub(super) fn graphics(doc: &mut CadDocument, e: &EntityType) -> Option<Vec<EntityType>> {
    let EntityType::Dimension(dim) = e else { return None };
    if !matches!(
        dim.as_ref(),
        Dimension::Ordinate(_) | Dimension::Arc(_) | Dimension::LargeRadial(_)
    ) {
        return None;
    }
    let base = dim.base();
    let style = doc.dim_styles.get(&base.style_name)?;
    let style = doc.dim_style_in_effect(style, &base.common.extended_data);
    let sizes = Sizes::of(&style);
    // A blank override draws no text; the linework stays.
    let mut text = label(doc, e);
    let mut parts: Vec<EntityType> = match dim.as_ref() {
        Dimension::Ordinate(d) => {
            let gap = style.dimexo * super::dimensions::dimension_scale(&style);
            if let Some(text) = text.as_deref_mut() {
                place_ordinate_text(d, text, &sizes);
            }
            segments(&d.leader_polyline(sizes.arrow, gap, None)).collect()
        }
        Dimension::Arc(d) => {
            if let Some(text) = text.as_deref_mut() {
                add_arc_symbol(text, style.dimarcsym);
                text.insertion_point = dim.base().text_middle_point;
                text.rotation = 0.;
            }
            arc_parts(d, &style, &sizes)?
        }
        Dimension::LargeRadial(d) => {
            let path = jog_path(d, drawn_jog_angle(d, &style));
            let mut parts: Vec<_> = segments(&path).collect();
            parts.extend(head(path[3], path[2], &sizes));
            if let Some(text) = text.as_deref_mut() {
                let up = upright((d.chord_point - d.definition_point).normalize());
                text.insertion_point = dim.base().text_middle_point;
                text.rotation = up.y.atan2(up.x);
            }
            parts
        }
        _ => return None,
    };
    parts.extend(text.map(EntityType::MText));
    for part in &mut parts {
        *part.common_mut() = dim.base().common.clone();
        part.common_mut().owner_handle = acadrust::Handle::NULL;
        part.common_mut().extended_data = Default::default();
        part.common_mut().handle = acadrust::Handle::NULL;
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dstyle_override_keeps_the_others() {
        let other = [XDataValue::Integer16(40), XDataValue::Real(2.)];
        let mut record = ExtendedDataRecord::new("ACAD");
        for value in [XDataValue::String("DSTYLE".into()), XDataValue::ControlString("{".into())]
            .into_iter()
            .chain(other.clone())
            .chain([XDataValue::ControlString("}".into())])
        {
            record.add_value(value);
        }
        let mut data = ExtendedData::new();
        data.add_record(record);
        data.add_record(ExtendedDataRecord::new("OTHER"));
        for angle in [0.5, 0.75] {
            set_dstyle_real(&mut data, DIMJOGANG, angle);
            let values = &data.get_record("ACAD").expect("record").values;
            assert_eq!(values[2..4], other);
            assert_eq!(values[4..6], [XDataValue::Integer16(50), XDataValue::Real(angle)]);
            assert_eq!(values.len(), 7);
        }
        assert!(data.get_record("OTHER").is_some());
    }

    fn drawing(jog_angle: f64) -> CadDocument {
        let mut doc = CadDocument::new();
        let mut style = DimStyle::new("D");
        style.handle = doc.allocate_handle();
        style.dimtxt = 2.5;
        style.dimasz = 2.;
        style.dimjogang = jog_angle;
        doc.dim_styles.add(style).expect("style");
        doc
    }

    fn jogged_entity(entity_angle: f64) -> EntityType {
        let mut d = DimensionLargeRadial {
            definition_point: Vector3::ZERO,
            chord_point: Vector3::new(100., 0., 0.),
            override_center: Vector3::new(40., 20., 0.),
            jog_point: Vector3::new(70., 10., 0.),
            jog_angle: entity_angle,
            ..DimensionLargeRadial::default()
        };
        d.base.style_name = "D".into();
        EntityType::Dimension(Box::new(Dimension::LargeRadial(d)))
    }

    fn arc_entity() -> EntityType {
        let mut d = DimensionArc {
            center_point: Vector3::ZERO,
            first_extension_point: Vector3::new(100., 0., 0.),
            second_extension_point: Vector3::new(0., 100., 0.),
            arc_start_parameter: 0.,
            arc_end_parameter: std::f64::consts::FRAC_PI_2,
            definition_point: polar(std::f64::consts::FRAC_PI_4) * 120.,
            ..DimensionArc::default()
        };
        d.base.style_name = "D".into();
        EntityType::Dimension(Box::new(Dimension::Arc(d)))
    }

    fn with_arrow_size(mut e: EntityType, size: f64) -> EntityType {
        let mut record = ExtendedDataRecord::new("ACAD");
        for value in [
            XDataValue::String("DSTYLE".into()),
            XDataValue::ControlString("{".into()),
            XDataValue::Integer16(41),
            XDataValue::Real(size),
            XDataValue::ControlString("}".into()),
        ] {
            record.add_value(value);
        }
        e.common_mut().extended_data.add_record(record);
        e
    }

    fn arrows(parts: &[EntityType]) -> Vec<f64> {
        parts
            .iter()
            .filter_map(|p| match p {
                // The tip and the two barb corners.
                EntityType::Solid(s) => Some(s.first_corner.distance(&((s.second_corner + s.third_corner) * 0.5))),
                _ => None,
            })
            .collect()
    }

    /// Angle between the zigzag of the jog and the radius.
    fn jog_of(parts: &[EntityType]) -> f64 {
        let lines: Vec<_> = parts
            .iter()
            .filter_map(|p| match p {
                EntityType::Line(l) => Some(l.end - l.start),
                _ => None,
            })
            .collect();
        (lines[1].y / lines[1].x).atan().abs().to_degrees()
    }

    #[test]
    fn a_dstyle_override_sizes_the_graphics() {
        let mut doc = drawing(std::f64::consts::FRAC_PI_4);
        for e in [arc_entity(), jogged_entity(0.)] {
            let parts = graphics(&mut doc, &with_arrow_size(e, 8.)).expect("graphics");
            let sizes = arrows(&parts);
            assert!(!sizes.is_empty() && sizes.iter().all(|a| (a - 8.).abs() < 1e-9), "{sizes:?}");
        }
    }

    #[test]
    fn the_jog_angle_of_the_dimension_wins_over_the_style() {
        let mut doc = drawing(std::f64::consts::FRAC_PI_4);
        for (own, want) in [(0., 45.), (30_f64.to_radians(), 30.)] {
            let parts = graphics(&mut doc, &jogged_entity(own)).expect("graphics");
            assert!((jog_of(&parts) - want).abs() < 1e-9, "{own}: {}", jog_of(&parts));
        }
    }

    #[test]
    fn an_unusable_jog_angle_draws_finite_lines() {
        for bad in [0., -1., f64::NAN, f64::INFINITY] {
            let parts = graphics(&mut drawing(bad), &jogged_entity(bad)).expect("graphics");
            for p in &parts {
                if let EntityType::Line(l) = p {
                    assert!(l.start.length().is_finite() && l.end.length().is_finite(), "{bad}: {l:?}");
                }
            }
            assert!((jog_of(&parts) - 45.).abs() < 1e-9, "{bad}");
        }
    }

    /// The arrowhead is a boxed SOLID with its tip on the witness point and its
    /// barbs one arrow size back along the leader, a sixth of it to each side;
    /// a tick replaces it, and a style with neither draws nothing.
    #[test]
    fn an_arrowhead_is_a_filled_triangle_from_the_tip() {
        let (tip, toward) = (Vector3::new(3., 4., 0.), Vector3::new(3., 14., 0.));
        let sizes = Sizes { height: 2.5, gap: 0.625, arrow: 6., tick: 0. };
        let Some(EntityType::Solid(s)) = head(tip, toward, &sizes) else {
            panic!("a filled arrowhead")
        };
        assert_eq!(s.first_corner, tip);
        assert_eq!((s.second_corner + s.third_corner) * 0.5, Vector3::new(3., 10., 0.));
        assert_eq!(s.second_corner.distance(&s.third_corner), 2.);
        let tick = Sizes { tick: 1., ..sizes };
        assert!(matches!(head(tip, toward, &tick), Some(EntityType::Line(_))));
        let none = Sizes { arrow: 0., ..sizes };
        assert!(head(tip, toward, &none).is_none());
    }

    #[test]
    fn a_style_without_arrows_draws_none() {
        let mut doc = drawing(std::f64::consts::FRAC_PI_4);
        doc.dim_styles.get_mut("D").expect("style").dimasz = 0.;
        for e in [arc_entity(), jogged_entity(0.)] {
            let parts = graphics(&mut doc, &e).expect("graphics");
            assert!(!parts.iter().any(|p| matches!(p, EntityType::Solid(_))));
        }
    }

    /// A short arc of a huge circle: `along² - |p|²` loses every digit.
    #[test]
    fn extension_lines_of_a_huge_radius_meet_the_dimension_arc() {
        let (big, half) = (1e9, 5e-9_f64.asin());
        let d = DimensionArc {
            center_point: Vector3::ZERO,
            first_extension_point: polar(0.3 - half) * big,
            second_extension_point: polar(0.3 + half) * big,
            arc_start_parameter: 0.3 - half,
            arc_end_parameter: 0.3 + half,
            ..DimensionArc::default()
        };
        assert!(extension_ends(&d, 4.).is_none(), "4 is inside the lines, 5 apart from the bisector");
        let ends = extension_ends(&d, 6.).expect("they meet");
        for end in ends {
            assert!((end.length() - 6.).abs() < 1e-3, "{}", end.length());
        }
    }

    /// The dimension arc that only touches the extension lines is a half turn,
    /// not an empty arc.
    #[test]
    fn a_tangent_dimension_arc_is_a_half_turn() {
        let half = 0.4_f64;
        let d = DimensionArc {
            center_point: Vector3::ZERO,
            first_extension_point: polar(-half) * 10.,
            second_extension_point: polar(half) * 10.,
            arc_start_parameter: -half,
            arc_end_parameter: half,
            ..DimensionArc::default()
        };
        let [a, b] = extension_ends(&d, 10. * half.sin() * (1. + 1e-15)).expect("tangent");
        let turn = (angle_of(b) - angle_of(a)).rem_euclid(TAU);
        assert!((turn - std::f64::consts::PI).abs() < 1e-6, "{turn}");
    }

    #[test]
    fn a_center_on_the_radius_is_refused_far_from_the_origin() {
        let (from, to) = ([1e8 + 0.1, 1e8 + 0.3], [1e8 + 70.2, 1e8 + 90.7]);
        let on_line = [from[0] + (to[0] - from[0]) * 0.3, from[1] + (to[1] - from[1]) * 0.3];
        let r = Request {
            mode: DimensionMode::JoggedRadius,
            from,
            to,
            vertex: None,
            axis: None,
            offset: 0.,
            rotation_deg: None,
            dim_line_point: None,
            ext_line_rotation_deg: None,
            datum: None,
            center_override: Some(on_line),
            jog_at: None,
            jog_angle_deg: None,
        };
        let doc = drawing(std::f64::consts::FRAC_PI_4);
        let style = doc.dim_styles.get("D").expect("style");
        let err = jogged(&r, style, &Sizes::of(style)).expect_err("on the radius line");
        assert!(err.message().contains("off the radius line"), "{}", err.message());
    }
}

