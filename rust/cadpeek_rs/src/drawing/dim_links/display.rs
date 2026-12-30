//! Retain the private block and its identities. A rigid displacement needs
//! no formatting. For changed lengths, carry each witness/arrow in its own
//! dimension frame and let acadrust evaluate the effective DIMSTYLE.
use super::{
    geometry, ink, near, witnesses, Batch, CadDocument, Dimension, EntityType, Handle, Vector3,
};
use crate::drawing::dimensions::label_content;
use kurbo::Line;
use std::f64::consts::TAU;

pub(super) fn members(
    doc: &CadDocument,
    dim: &Dimension,
    rigid: bool,
) -> Result<Vec<Handle>, String> {
    let base = dim.base();
    let owner = doc
        .block_records
        .get("*Model_Space")
        .ok_or("missing Model")?
        .handle;
    let name = &base.block_name;
    let locked = |layer: &str| doc.layers.get(layer).is_none_or(|l| l.is_locked());
    if base.common.owner_handle != owner
        || locked(&base.common.layer)
        || base.normal != Vector3::UNIT_Z
        || base.insertion_point != Vector3::ZERO
        || base.insertion_rotation != 0.
        || base.insertion_scale != Vector3::new(1., 1., 1.)
        || !rigid && base.text_user_positioned
        || base.text_rotation != 0.
        || base.horizontal_direction != 0.
        || dim.definition_point().z != 0.
        || base.text_middle_point.z != 0.
        || witnesses(dim)?.iter().any(|p| p.z != 0.)
    {
        return Err("expected planar model dimension with automatic placement".into());
    }
    let b = doc
        .block_records
        .get(name)
        .filter(|b| b.is_anonymous() && name.starts_with("*D"))
        .ok_or("missing private block")?;
    let mut labels = 0;
    for &id in &b.entity_handles {
        let e = doc.get_entity(id).ok_or("missing graphic")?;
        let c = e.common();
        if c.owner_handle != b.handle
            || locked(&c.layer)
            || !c.reactors.is_empty()
            || c.xdictionary_handle.is_some()
        {
            return Err(format!("protected graphic {id}"));
        }
        match e {
            EntityType::MText(t)
                if t.normal == Vector3::UNIT_Z
                    && (if rigid {
                        t.insertion_point.z == 0.
                    } else {
                        near(t.insertion_point, base.text_middle_point)
                    })
                    && !t.value.contains("%<")
                    && t.column_data.column_type == 0 =>
            {
                labels += 1
            }
            _ if cad_kernel::as_insert(e).is_some_and(|i| {
                i.normal == Vector3::UNIT_Z
                    && !i.has_attributes()
                    && i.row_count == 1
                    && i.column_count == 1
            }) => {}
            EntityType::Point(_)
            | EntityType::Line(_)
            | EntityType::Arc(_)
            | EntityType::Solid(_) => {}
            _ => return Err(format!("unsupported display graphic {id}")),
        }
    }
    if labels != 1 {
        return Err("expected a single centered MTEXT".into());
    }
    Ok(b.entity_handles.clone())
}

mod solid;

fn formatted(doc: &mut CadDocument, d: &Dimension) -> Result<String, String> {
    let mut detached = d.clone();
    detached.base_mut().block_name.clear();
    let parts = doc.explode_entity(&EntityType::Dimension(Box::new(detached)));
    parts
        .iter()
        .find_map(|e| match e {
            EntityType::MText(m) => Some(label_content(&m.value).to_owned()),
            _ => None,
        })
        .ok_or_else(|| "cannot format dimension".into())
}

fn perp(u: Vector3) -> Vector3 {
    Vector3::new(-u.y, u.x, 0.)
}
fn angle(u: Vector3) -> f64 {
    u.y.atan2(u.x)
}
/// Unit baseline direction of a dimension label MTEXT.
///
/// A DWG label keeps its direction only in the X axis and loads with
/// `rotation == 0`, a DXF one may carry only group 50. Read it through the
/// shared [`cad_kernel::mtext_rotation`] so every placement check agrees.
pub(super) fn text_direction(t: &acadrust::entities::MText) -> Vector3 {
    let (s, c) = cad_kernel::mtext_rotation(t).sin_cos();
    Vector3::new(c, s, 0.)
}
fn readable(u: Vector3) -> Vector3 {
    if u.x < 0. || u.x == 0. && u.y < 0. {
        -u
    } else {
        u
    }
}

struct Frame {
    axis: Vector3,
    tips: [Vector3; 2],
    points: [Vector3; 2],
}

impl Frame {
    fn new(dim: &Dimension, p: [Vector3; 2], anchor: Vector3) -> Result<Self, String> {
        let v = p[1] - p[0];
        let axis = match dim {
            Dimension::Linear(d) => Vector3::new(d.rotation.cos(), d.rotation.sin(), 0.),
            Dimension::Aligned(_) => v.normalize(),
            _ => return Err("not a length".into()),
        };
        if v.dot(&axis) == 0. || !v.dot(&axis).is_finite() {
            return Err("collapsed dimension".into());
        }
        let n = perp(axis);
        Ok(Self {
            axis,
            tips: p.map(|q| q + n * (anchor - q).dot(&n)),
            points: p,
        })
    }
    fn middle(&self) -> Vector3 {
        (self.tips[0] + self.tips[1]) * 0.5
    }
    fn rotate(&self, old: &Self, v: Vector3) -> Vector3 {
        self.axis * v.dot(&old.axis) + perp(self.axis) * v.dot(&perp(old.axis))
    }
    fn reposition(
        &self,
        old: &Self,
        parts: &mut [EntityType],
        label: &str,
        ink: Option<ink::Ink>,
    ) -> Result<(), String> {
        let [EntityType::Line(a), EntityType::Line(b), EntityType::Line(bar), i, j, EntityType::MText(t), EntityType::Point(p), EntityType::Point(q), EntityType::Point(r)] =
            parts
        else {
            return Err("unsupported length display topology".into());
        };
        let i = crate::expander::as_insert_mut(i).ok_or("missing first arrow")?;
        let j = crate::expander::as_insert_mut(j).ok_or("missing second arrow")?;
        if !near(p.location, old.points[0])
            || !near(q.location, old.points[1])
            || !near(r.location, old.tips[1])
        {
            return Err("stale definition points".into());
        }
        p.location = self.points[0];
        q.location = self.points[1];
        r.location = self.tips[1];
        for (k, (ext, tick)) in [(a, i), (b, j)].into_iter().enumerate() {
            let foot = old.points[k];
            let tip = old.tips[k];
            let n = perp(old.axis);
            if !near(tick.insert_point, tip)
                || !near(ext.start, foot + n * (ext.start - foot).dot(&n))
                || !near(ext.end, tip + n * (ext.end - tip).dot(&n))
            {
                return Err("stale extension geometry".into());
            }
            let shift = (self.tips[k] - self.points[k]).dot(&perp(self.axis));
            if (tip - foot).dot(&n) * shift < 0. {
                return Err("extension changed side".into());
            }
            ext.start = self.points[k] + self.rotate(old, ext.start - foot);
            ext.end = self.tips[k] + self.rotate(old, ext.end - tip);
            tick.insert_point = self.tips[k];
            tick.rotation = (tick.rotation + angle(self.axis) - angle(old.axis)).rem_euclid(TAU);
        }
        let u = old.axis;
        for (k, end) in [&mut bar.start, &mut bar.end].into_iter().enumerate() {
            let offset = *end - old.tips[k];
            if !near(*end, old.tips[k] + u * offset.dot(&u)) {
                return Err("nonstandard dimension bar".into());
            }
            *end = self.tips[k] + self.rotate(old, offset);
        }
        if (bar.end - bar.start).dot(&(self.tips[1] - self.tips[0])) <= 0. {
            return Err("inverted bar".into());
        }
        let start = t.value.len() - label_content(&t.value).len();
        t.value.replace_range(start.., label);
        let v = readable(self.axis);
        let n = perp(readable(u));
        let gap = (t.insertion_point - old.middle()).dot(&n);
        if !near(t.insertion_point, old.middle() + n * gap)
            || !near(text_direction(t), readable(u))
        {
            return Err("off-center text".into());
        }
        let gap = if let Some(ink) = ink.filter(|ink| {
            // Do not silently replace an unexplained original placement.
            let saved = ink.clearance + t.extents_height * 0.5;
            t.extents_height > 0. && near(t.insertion_point, old.middle() + n * saved)
        }) {
            t.extents_width = ink.width;
            t.extents_height = ink.height;
            ink.clearance + ink.height * 0.5
        } else {
            gap
        };
        t.insertion_point = self.middle() + perp(v) * gap;
        t.rotation = angle(v).rem_euclid(TAU);
        t.dwg_x_direction = Some(v);
        Ok(())
    }
}

fn length(
    doc: &mut CadDocument,
    dim: &mut Dimension,
    points: [Vector3; 2],
    parts: &mut [EntityType],
    fonts: &ink::Fonts,
) -> Result<(), String> {
    let before = dim.clone();
    let old_points = match dim {
        Dimension::Linear(d) => [d.first_point, d.second_point],
        Dimension::Aligned(d) => [d.first_point, d.second_point],
        _ => return Err("unsupported dimension".into()),
    };
    let def = dim.definition_point();
    let old = Frame::new(dim, old_points, def)?;
    let offset = (def - old_points[0]).dot(&perp(old.axis));
    let mut new = Frame::new(dim, points, points[0] + perp(old.axis) * offset)?;
    if matches!(dim, Dimension::Aligned(_)) {
        new.tips = points.map(|p| p + perp(new.axis) * offset);
    }
    if (old.tips[1] - old.tips[0]).dot(&(new.tips[1] - new.tips[0])) <= 0. {
        return Err("collapsed or reversed dimension".into());
    }
    let delta = points[0] - old_points[0];
    let rigid = old_points[1] + delta == points[1];
    let base = dim.base();
    let style = doc
        .dim_styles
        .get(&base.style_name)
        .ok_or("missing style")?;
    let style = doc.dim_style_in_effect(style, &base.common.extended_data);
    let closed = parts.iter().any(|e| matches!(e, EntityType::Solid(_)));
    let horizontal = style.dimtih && (old.axis.y != 0. || new.axis.y != 0.);
    if !rigid {
        // The cached zigzag is not one of the bars the frame below knows how to
        // move or rebuild: a non-rigid follow would drop it or misplace it.
        if crate::drawing::dim_jog::position(dim).is_some() {
            return Err("a jogged dimension follows only a rigid move of both witnesses".into());
        }
        if style.dimalt
            || style.dimtol
            || style.dimlim
            || style.dimlunit != 2
            || style.dimjust != 0
            || style.dimlfac <= 0.
            || !style.dimlfac.is_finite()
            || !near(old.tips[1], def)
            || !crate::writeback::close(dim.measurement() * style.dimlfac, base.actual_measurement)
            || (horizontal && (!closed || style.dimtad != 0 || style.dimtvp != 0.))
        {
            return Err("unsupported or stale dimension style".into());
        }
        let prior = formatted(doc, dim)?;
        if !parts
            .iter()
            .any(|e| matches!(e,EntityType::MText(m) if label_content(&m.value)==prior))
        {
            return Err("style disagrees with cached label".into());
        }
    }
    match dim {
        Dimension::Linear(d) => {
            [d.first_point, d.second_point] = points;
        }
        Dimension::Aligned(d) => {
            [d.first_point, d.second_point] = points;
        }
        _ => return Err("unsupported dimension".into()),
    }
    if rigid {
        dim.set_definition_point(def + delta);
        crate::drawing::dim_jog::carry(dim, |at| at + delta).map_err(|e| e.message().to_owned())?;
        for e in parts {
            e.translate(delta)
        }
    } else {
        dim.set_definition_point(new.tips[1]);
        dim.base_mut().actual_measurement = dim.measurement() * style.dimlfac;
        if style.dimfxlon {
            return solid::fixed_extensions(doc, &before, (&old, &new), parts, &style);
        }
        if closed {
            // DIMTIH keeps inside text horizontal even when one witness
            // rotates the dimension. Only the native block builder handles
            // the break in the bar. Never rotate that text with the frame.
            solid::refresh(doc, &before, dim, parts)?;
            if horizontal
                && !parts.iter().any(|e| {
                    matches!(e, EntityType::MText(t)
                if near(t.insertion_point, new.middle())
                    && near(text_direction(t), Vector3::UNIT_X))
                })
            {
                return Err("expected centered horizontal DIMTIH text".into());
            }
            return Ok(());
        }
        let label = formatted(doc, dim)?;
        let ink = if dim.base().text_override().is_some_and(|s| s != "<>") {
            None
        } else {
            ink::layout(doc, &style, parts, &label, fonts)
        };
        new.reposition(&old, parts, &label, ink)?;
    }
    Ok(())
}

fn angular(dim: &mut Dimension, p: [Vector3; 4], parts: &mut [EntityType]) -> Result<(), String> {
    let Dimension::Angular2Ln(d) = dim else {
        return Err("expected angular dimension".into());
    };
    let old = [
        d.first_point,
        d.second_point,
        d.angle_vertex,
        d.definition_point,
    ];
    let center = |[a, b, c, d]: [Vector3; 4]| {
        let point = geometry::crossing(
            Line::new(geometry::xy(a), geometry::xy(b)),
            Line::new(geometry::xy(c), geometry::xy(d)),
        )
        .ok_or("undefined angular center")?;
        Ok::<_, String>(Vector3::new(point.x, point.y, 0.))
    };
    for i in [0, 2] {
        if old[i + 1] + (p[i] - old[i]) != p[i + 1] {
            return Err("rotated angular leg".into());
        }
    }
    let origin = center(old)?;
    let delta = center(p)? - origin;
    let [EntityType::Arc(arc), left, right, EntityType::MText(_), EntityType::Point(mark), EntityType::Point(v), EntityType::Point(a), EntityType::Point(b), EntityType::Point(end)] =
        parts
    else {
        return Err("unsupported angular display topology".into());
    };
    if cad_kernel::as_insert(left).is_none()
        || cad_kernel::as_insert(right).is_none()
        || !near(arc.center, origin)
        || !near(mark.location, d.dimension_arc)
        || ![a.location, b.location, v.location, end.location]
            .into_iter()
            .zip(old)
            .all(|(x, y)| near(x, y))
    {
        return Err("stale angular graphics".into());
    }
    [a.location, b.location, v.location, end.location] = p;
    d.dimension_arc = d.dimension_arc + delta;
    mark.location = d.dimension_arc;
    [
        d.first_point,
        d.second_point,
        d.angle_vertex,
        d.definition_point,
    ] = p;
    d.base.definition_point = d.definition_point;
    for e in parts
        .iter_mut()
        .take_while(|e| !matches!(e, EntityType::Point(_)))
    {
        e.translate(delta)
    }
    Ok(())
}

pub(super) fn refresh(
    doc: &mut CadDocument,
    batch: &mut Batch,
    h: Handle,
    points: &[Vector3],
    fonts: &ink::Fonts,
) -> Result<(), String> {
    let Some(EntityType::Dimension(src)) = doc.get_entity(h) else {
        return Err("missing dimension".into());
    };
    let ids = members(doc, src, false)?;
    let mut dim = src.clone();
    let mut parts = ids
        .iter()
        .map(|&id| doc.get_entity(id).cloned().ok_or("missing member"))
        .collect::<Result<Vec<_>, _>>()?;
    match points {
        [a, b] => length(doc, &mut dim, [*a, *b], &mut parts, fonts)?,
        [a, b, c, d] => angular(&mut dim, [*a, *b, *c, *d], &mut parts)?,
        _ => return Err("unsupported witnesses".into()),
    }
    for (id, mut part) in ids.into_iter().zip(parts) {
        if let EntityType::MText(t) = &part {
            dim.base_mut().text_middle_point = t.insertion_point;
        }
        if doc.get_entity(id) == Some(&part) {
            continue;
        }
        part.common_mut().raw_record = None;
        if crate::text_decode::entity_has_invalid_coords(&part) {
            return Err("invalid graphic".into());
        }
        *doc.get_entity_mut(id).ok_or("lost member")? = part;
        batch.modified.insert(id);
    }
    dim.base_mut().common.raw_record = None;
    let next = EntityType::Dimension(dim);
    if crate::text_decode::entity_has_invalid_coords(&next) {
        return Err("invalid dimension".into());
    }
    *doc.get_entity_mut(h).ok_or("lost dimension")? = next;
    batch.modified.insert(h);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{DimensionLinear, Insert, MText, Point};
    use std::f64::consts::FRAC_PI_2;

    fn vertical_frame(top: f64) -> (Dimension, Frame) {
        let p = [Vector3::ZERO, Vector3::new(0., top, 0.)];
        let dim = Dimension::Linear(DimensionLinear::vertical(p[0], p[1]));
        let frame = Frame::new(&dim, p, Vector3::new(5., 0., 0.)).unwrap();
        (dim, frame)
    }

    /// The nine-member block of a vertical length dimension, with its label
    /// direction given either as a DWG axis or as a DXF angle.
    fn vertical_parts(old: &Frame, rotation: f64, axis: Option<Vector3>) -> Vec<EntityType> {
        let line = |a: Vector3, b: Vector3| {
            EntityType::Line(acadrust::entities::Line::from_coords(a.x, a.y, a.z, b.x, b.y, b.z))
        };
        let n = perp(old.axis);
        let point = |v: Vector3| EntityType::Point(Point::from_coords(v.x, v.y, v.z));
        let mut label = MText::new();
        label.value = "10".into();
        label.insertion_point = old.middle() + n * -1.5;
        label.rotation = rotation;
        label.dwg_x_direction = axis;
        vec![
            line(old.points[0] + n * -0.5, old.tips[0] + n * -1.),
            line(old.points[1] + n * -0.5, old.tips[1] + n * -1.),
            line(old.tips[0], old.tips[1]),
            EntityType::Insert(Box::new(Insert::new("_Oblique", old.tips[0]))),
            EntityType::Insert(Box::new(Insert::new("_Oblique", old.tips[1]))),
            EntityType::MText(Box::new(label)),
            point(old.points[0]),
            point(old.points[1]),
            point(old.tips[1]),
        ]
    }

    fn label(parts: &[EntityType]) -> &MText {
        match &parts[5] {
            EntityType::MText(t) => t,
            _ => unreachable!(),
        }
    }

    #[test]
    fn text_direction_reads_the_dwg_axis_before_the_angle() {
        let mut t = MText::new();
        t.dwg_x_direction = Some(Vector3::new(0., 2.5, 0.));
        assert!(near(text_direction(&t), Vector3::new(FRAC_PI_2.cos(), 1., 0.)));
        t.dwg_x_direction = None;
        t.rotation = FRAC_PI_2;
        assert!(near(text_direction(&t), Vector3::new(FRAC_PI_2.cos(), 1., 0.)));
        // A zero axis carries no direction and falls back to the angle.
        t.dwg_x_direction = Some(Vector3::ZERO);
        t.rotation = 0.;
        assert!(near(text_direction(&t), Vector3::UNIT_X));
    }

    #[test]
    fn a_vertical_label_moves_with_its_dimension_whether_dwg_or_dxf() {
        let (_, old) = vertical_frame(10.);
        let (_, new) = vertical_frame(12.);
        let up = Vector3::new(0., 1., 0.);
        // DWG: rotation stays 0, the axis is vertical (any length). DXF: group 50 only.
        for (rotation, axis) in [(0., Some(up)), (0., Some(up * 3.)), (FRAC_PI_2, None)] {
            let mut parts = vertical_parts(&old, rotation, axis);
            new.reposition(&old, &mut parts, "12", None)
                .unwrap_or_else(|e| panic!("{rotation} {axis:?}: {e}"));
            let t = label(&parts);
            assert_eq!(t.value, "12");
            assert!(near(text_direction(t), readable(new.axis)), "{rotation} {axis:?}");
            assert!(near(t.insertion_point, new.middle() + perp(readable(new.axis)) * -1.5));
            // The rewritten label agrees with itself in both encodings.
            assert!(t.dwg_x_direction.is_some_and(|v| near(v, readable(new.axis))));
            assert!(near(Vector3::new(t.rotation.cos(), t.rotation.sin(), 0.), readable(new.axis)));
        }
    }

    #[test]
    fn a_label_that_does_not_run_along_the_dimension_is_still_refused() {
        let (_, old) = vertical_frame(10.);
        let (_, new) = vertical_frame(12.);
        // A horizontal DWG axis, a stale zero angle without an axis, and an
        // upside-down axis are all off the readable vertical baseline.
        for (rotation, axis) in [
            (0., Some(Vector3::UNIT_X)),
            (FRAC_PI_2, Some(Vector3::UNIT_X)),
            (0., None),
            (0., Some(Vector3::new(0., -1., 0.))),
        ] {
            let mut parts = vertical_parts(&old, rotation, axis);
            assert_eq!(
                new.reposition(&old, &mut parts, "12", None),
                Err("off-center text".to_string()),
                "{rotation} {axis:?}"
            );
            assert_eq!(label(&parts).insertion_point, old.middle() + perp(old.axis) * -1.5);
        }
    }
}
