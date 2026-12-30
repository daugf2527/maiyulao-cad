//! DIMJOGLINE: a jog drawn on the line of a linear or aligned dimension. The
//! measurement stays; AutoCAD keeps the jog's place in extended data.
use super::{dim_modes::Sizes, entities::point, schema::Point};
use crate::CadError;
use acadrust::{
    entities::Dimension,
    tables::AppId,
    types::Transform,
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, EntityType, Handle, Line, Vector3,
};

/// The application and group pairs of Autodesk's "Dimension joglines" sample.
const APPLICATION: &str = "ACAD_DSTYLE_DIMJAG_POSITION";
/// AutoCAD's default jog height, in text heights.
const HEIGHT_FACTOR: f64 = 1.5;

/// The stored place of the jog.
///
/// AutoCAD keeps it as a plain 1010 point, which `ExtendedData::apply_transform`
/// leaves alone: that transform carries only 1011 world positions, 1012
/// displacements and 1013 directions. Switching to 1011 would break the record
/// AutoCAD reads, so every edit that moves a dimension's geometry carries the
/// jog itself, through [`carry`].
pub(super) fn position(dim: &Dimension) -> Option<Vector3> {
    let record = dim.base().common.extended_data.get_record(APPLICATION)?;
    record.values.iter().find_map(|v| match v {
        XDataValue::Point3D(p) => Some(*p),
        _ => None,
    })
}

fn set_position(dim: &mut Dimension, at: Vector3) {
    let mut record = ExtendedDataRecord::new(APPLICATION);
    for value in [
        XDataValue::Integer16(387),
        XDataValue::Integer16(3),
        XDataValue::Integer16(389),
        XDataValue::Point3D(at),
    ] {
        record.add_value(value);
    }
    let data = &mut dim.base_mut().common.extended_data;
    data.remove_record(APPLICATION);
    data.add_record(record);
}

/// Move the jog of an existing dimension with its geometry, in place: the
/// rest of the record and its place among the dimension's records stay as
/// read. Returns whether the jog moved. A dimension without a jog is left
/// alone.
pub(super) fn carry(dim: &mut Dimension, map: impl Fn(Vector3) -> Vector3) -> Result<bool, CadError> {
    let Some(mut record) = dim.base().common.extended_data.get_record(APPLICATION).cloned() else {
        return Ok(false);
    };
    let Some(slot) = record.values.iter_mut().find_map(|v| match v {
        XDataValue::Point3D(p) => Some(p),
        _ => None,
    }) else {
        return Ok(false);
    };
    let moved = map(*slot);
    if !(moved.x.is_finite() && moved.y.is_finite() && moved.z.is_finite()) {
        return Err(CadError::invalid_args("jog position beyond coordinate range"));
    }
    if moved == *slot {
        return Ok(false);
    }
    *slot = moved;
    let common = &mut dim.base_mut().common;
    common.extended_data.upsert_record(record);
    common.raw_record = None;
    Ok(true)
}

/// [`carry`] the jog through the transform that moved its dimension.
pub(super) fn transform(dim: &mut Dimension, matrix: &Transform) -> Result<bool, CadError> {
    carry(dim, |p| matrix.apply(p))
}

/// Put a jog on a new dimension, before its graphics are drawn.
pub(super) fn attach(doc: &mut CadDocument, dim: &mut Dimension, at: Point) -> Result<(), CadError> {
    if !at.iter().all(|v| v.is_finite()) {
        return Err(CadError::invalid_args("jog_at must be finite"));
    }
    if !matches!(dim, Dimension::Linear(_) | Dimension::Aligned(_)) {
        return Err(CadError::invalid_args("jog_at needs a linear, aligned or jogged_radius dimension"));
    }
    if !doc.app_ids.contains(APPLICATION) {
        let mut app = AppId::new(APPLICATION);
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).map_err(|e| CadError::runtime(e.to_string()))?;
    }
    let (on, u) = line_of(dim).ok_or_else(|| CadError::invalid_args("jog_at needs a dimension line"))?;
    set_position(dim, on + u * (point(at) - on).dot(&u));
    Ok(())
}

/// A point of the dimension line and its direction.
fn line_of(dim: &Dimension) -> Option<(Vector3, Vector3)> {
    let (on, along) = match dim {
        Dimension::Linear(d) => (
            d.definition_point,
            Vector3::new(d.rotation.cos(), d.rotation.sin(), 0.),
        ),
        Dimension::Aligned(d) => (d.definition_point, d.second_point - d.first_point),
        _ => return None,
    };
    Some((on, along.normalize()))
}

/// Replace the stretch of dimension line around the jog with a zigzag.
pub(super) fn draw(
    dim: &Dimension,
    sizes: &Sizes,
    parts: &mut Vec<EntityType>,
) -> Result<(), CadError> {
    let Some(at) = position(dim) else {
        return Ok(());
    };
    let (on, u) = line_of(dim).ok_or_else(|| CadError::invalid_args("jog on a dimension without a dimension line"))?;
    let n = Vector3::new(-u.y, u.x, 0.);
    let along = |p: Vector3| (p - on).dot(&u);
    let on_line = |p: Vector3| {
        (p - on).dot(&n).abs() <= super::path::EPS * p.length().max(on.length())
    };
    let height = HEIGHT_FACTOR * sizes.height;
    let (center, half) = (along(at), height * 0.25);
    let found = parts.iter().position(|part| match part {
        EntityType::Line(l) => {
            let (a, b) = (along(l.start), along(l.end));
            on_line(l.start)
                && on_line(l.end)
                && a.min(b) < center - half
                && a.max(b) > center + half
        }
        _ => false,
    });
    let index = found.ok_or_else(|| CadError::invalid_args("jog_at must be on the dimension line, clear of its ends and text"))?;
    let EntityType::Line(line) = parts.remove(index) else {
        return Err(CadError::runtime("lost dimension line"));
    };
    let (start, end) = if along(line.start) <= along(line.end) {
        (line.start, line.end)
    } else {
        (line.end, line.start)
    };
    let foot = |t: f64| on + u * t;
    let path = [
        start,
        foot(center - half),
        foot(center - half / 3.) + n * (height * 0.5),
        foot(center + half / 3.) - n * (height * 0.5),
        foot(center + half),
        end,
    ];
    for (i, pair) in path.windows(2).enumerate() {
        let mut piece = Line::from_points(pair[0], pair[1]);
        piece.common = line.common.clone();
        piece.common.handle = Handle::NULL;
        parts.insert(index + i, EntityType::Line(piece));
    }
    // The exploder copies the dimension's extended data to every part.
    for part in parts {
        part.common_mut().extended_data = Default::default();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::writeback::near;
    use acadrust::entities::DimensionLinear;

    /// Another application's record, kept ahead of the jog.
    const OTHER: &str = "ACAD";

    /// A horizontal dimension whose jog sits at `at`, behind another record.
    fn jogged(at: Vector3) -> Dimension {
        let mut dim = Dimension::Linear(DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(100., 0., 0.)));
        let mut other = ExtendedDataRecord::new(OTHER);
        other.add_value(XDataValue::String("DSTYLE".into()));
        other.add_value(XDataValue::Point3D(Vector3::new(1., 2., 0.)));
        dim.base_mut().common.extended_data.add_record(other);
        set_position(&mut dim, at);
        dim
    }

    fn record_of(dim: &Dimension, app: &str) -> ExtendedDataRecord {
        dim.base().common.extended_data.get_record(app).cloned().expect("record")
    }

    fn order(dim: &Dimension) -> Vec<String> {
        dim.base().common.extended_data.records().into_iter().map(|r| r.application_name.clone()).collect()
    }

    #[test]
    fn the_jog_follows_every_transform_a_dimension_takes_in_autocad_form() {
        let at = Vector3::new(30., 15., 0.);
        let center = Vector3::new(10., 20., 0.);
        // The matrices Operation::matrix builds for move or copy, rotate and scale,
        // including a turn past a half circle and a shrink.
        for (name, matrix) in [
            ("move", Transform::from_translation(Vector3::new(5., -7., 0.))),
            ("far move", Transform::from_translation(Vector3::new(-1e9, 2.5e9, 0.))),
            ("rotate", Transform::from_rotation_with_origin(Vector3::UNIT_Z, 90_f64.to_radians(), center)),
            ("rotate back", Transform::from_rotation_with_origin(Vector3::UNIT_Z, (-270_f64).to_radians(), center)),
            ("scale", Transform::from_scaling_with_origin(Vector3::new(2., 2., 2.), center)),
            ("shrink", Transform::from_scaling_with_origin(Vector3::new(1e-3, 1e-3, 1e-3), center)),
        ] {
            let mut dim = jogged(at);
            let (labels, other, records) = (record_of(&dim, APPLICATION).values, record_of(&dim, OTHER), order(&dim));
            assert!(matches!(transform(&mut dim, &matrix), Ok(true)), "{name}");
            let moved = position(&dim).expect("jog kept");
            assert!(near(moved, matrix.apply(at)), "{name}: {moved:?}");
            let values = record_of(&dim, APPLICATION).values;
            // Still AutoCAD's record: the same labels, the place a plain 1010 point.
            assert_eq!(values.len(), labels.len(), "{name}");
            assert_eq!(values[..3], labels[..3], "{name}");
            assert!(matches!(values[3], XDataValue::Point3D(_)), "{name}: {values:?}");
            // Nothing else is touched, and the records keep their order.
            assert!(record_of(&dim, OTHER) == other, "{name}");
            assert_eq!(order(&dim), records, "{name}");
        }
    }

    #[test]
    fn two_transforms_in_turn_carry_the_jog_from_where_the_first_left_it() {
        let at = Vector3::new(30., 15., 0.);
        let first = Transform::from_translation(Vector3::new(5., -7., 0.));
        let second = Transform::from_rotation_with_origin(Vector3::UNIT_Z, 90_f64.to_radians(), Vector3::ZERO);
        let mut dim = jogged(at);
        assert!(matches!(transform(&mut dim, &first), Ok(true)));
        assert!(matches!(transform(&mut dim, &second), Ok(true)));
        assert!(near(position(&dim).unwrap(), second.apply(first.apply(at))));
    }

    #[test]
    fn a_dimension_without_a_jog_or_a_jog_that_stays_is_left_alone() {
        let matrix = Transform::from_translation(Vector3::new(5., -7., 0.));
        let mut plain = Dimension::Linear(DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(100., 0., 0.)));
        let before = plain.clone();
        assert!(matches!(transform(&mut plain, &matrix), Ok(false)));
        assert!(plain == before);
        // A jog record that holds no place has nothing to carry.
        let mut empty = plain.clone();
        let mut record = ExtendedDataRecord::new(APPLICATION);
        record.add_value(XDataValue::Integer16(387));
        empty.base_mut().common.extended_data.add_record(record);
        let before = empty.clone();
        assert!(matches!(transform(&mut empty, &matrix), Ok(false)));
        assert!(empty == before);
        // A map that keeps the place reports no move.
        let mut dim = jogged(Vector3::new(30., 15., 0.));
        let before = dim.clone();
        assert!(matches!(carry(&mut dim, |p| p), Ok(false)));
        assert!(dim == before);
    }

    #[test]
    fn a_jog_carried_beyond_the_coordinate_range_is_refused_and_left_as_read() {
        let at = Vector3::new(1e308, 15., 0.);
        for (name, matrix) in [
            ("scale", Transform::from_scaling_with_origin(Vector3::new(10., 10., 10.), Vector3::ZERO)),
            ("move", Transform::from_translation(Vector3::new(f64::MAX, 0., 0.))),
        ] {
            let mut dim = jogged(at);
            let before = dim.clone();
            let err = transform(&mut dim, &matrix).expect_err(name);
            assert!(err.message().contains("beyond coordinate range"), "{name}: {}", err.message());
            assert!(dim == before, "{name}");
        }
        let mut dim = jogged(Vector3::new(30., 15., 0.));
        assert!(carry(&mut dim, |_| Vector3::new(f64::NAN, 0., 0.)).is_err());
        assert_eq!(position(&dim), Some(Vector3::new(30., 15., 0.)));
    }
}
