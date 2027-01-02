//! Group placements and two-line corners, working only on native XY sources.
use super::super::geometry::{crossing, translated};
use super::{below, coords, corner_target, insert, line, point, replace, segment, Batch, Op, Point};
use crate::{
    decode_ctx::DocDecodeCtx, expander::as_insert_mut, geometry_core::TextSource, CadError,
};
use acadrust::{
    entities::{Arc, EntityCommon, MirrorOptions, TextHorizontalAlignment, TextVerticalAlignment},
    types::Transform,
    CadDocument, EntityType, Handle,
};
use kurbo::{Line, Point as P, Vec2};
use std::collections::HashSet;

fn weight(doc: &CadDocument, batch: &Batch, e: &EntityType) -> Result<usize, String> {
    if let Some(ins) = cad_kernel::as_insert(e) {
        return batch
            .costs
            .get(&ins.block_name.to_lowercase())
            .copied()
            .or_else(|| {
                doc.block_records
                    .get(&ins.block_name)
                    .map(|b| b.entity_handles.len())
            })
            .ok_or("missing block definition".into());
    }
    match e {
        EntityType::Line(_)
        | EntityType::Circle(_)
        | EntityType::Arc(_)
        | EntityType::Text(_)
        | EntityType::MText(_) => Ok(1),
        EntityType::LwPolyline(p) => Ok(p.vertices.len()),
        _ => Err(
            "placement requires LINE, ARC, CIRCLE, LWPOLYLINE, TEXT, MTEXT or static INSERT".into(),
        ),
    }
}

pub(super) fn array(
    doc: &mut CadDocument,
    batch: &mut Batch,
    h: Handle,
    rows: usize,
    cols: usize,
    [dx, dy]: Point,
) -> Result<Vec<Handle>, String> {
    let n = rows.saturating_mul(cols);
    let max_entities = super::super::MAX_DRAWING_ENTITIES;
    if !(2..=max_entities).contains(&n) || (rows > 1 && dy == 0.) || (cols > 1 && dx == 0.) {
        return Err(format!(
            "array requires 2..{max_entities} cells and nonzero spacing on each repeated axis"
        ));
    }
    let source = super::super::attributes::placement(doc, h)?.clone();
    batch.reserve(n - 1, weight(doc, batch, &source)?)?;
    let mut out = Vec::with_capacity(n);
    out.push(h);
    for i in 1..n {
        if i % 128 == 0 {
            crate::cache_version::check_cancelled()?;
        }
        let offset = point([(i % cols) as f64 * dx, (i / cols) as f64 * dy]);
        let mut copy = source.clone();
        if let Some(ins) = as_insert_mut(&mut copy) {
            // A translation must not decompose the signed scale or rotation.
            ins.insert_point = ins.insert_point + offset;
            let moved = Transform::from_translation(offset);
            ins.common.extended_data.apply_transform(&moved);
            for a in &mut ins.attributes {
                a.insertion_point = a.insertion_point + offset;
                if a.horizontal_alignment.to_value() != 0 || a.vertical_alignment.to_value() != 0 {
                    a.alignment_point = a.alignment_point + offset;
                }
            }
        } else {
            copy.apply_transform(&Transform::from_translation(offset));
        }
        if crate::writeback::same_geometry_payload(&source, &copy) {
            return Err("array spacing below coordinate precision".into());
        }
        out.push(insert(doc, copy)?);
    }
    batch.record_lineage(Op::Array, &[h], &out[1..]);
    Ok(out)
}

/// The width of the box `query` reports, its value decoded with the font of its style.
/// Readable text moves by it when its start and end swap.
fn text_width(e: &EntityType, source: TextSource<'_>) -> Option<f64> {
    let EntityType::Text(text) = e else {
        return None;
    };
    let [a, b, ..] = crate::geometry_core::text_corners_2d(text, source)?;
    Some((b.0 - a.0).hypot(b.1 - a.1))
}

/// Left-aligned text with a top, middle or bottom anchor hangs from the alignment point. The
/// pinned reader moves only the insertion point by the width, so move the anchor along with it.
fn keep_left_anchor(source: &EntityType, image: &mut EntityType, transform: &Transform) {
    let (EntityType::Text(old), EntityType::Text(new)) = (source, image) else {
        return;
    };
    if new.horizontal_alignment != TextHorizontalAlignment::Left
        || new.vertical_alignment == TextVerticalAlignment::Baseline
    {
        return;
    }
    let shift = new.insertion_point - transform.apply(old.insertion_point);
    if let Some(anchor) = old.alignment_point {
        new.alignment_point = Some(transform.apply(anchor) + shift);
    }
}

pub(super) fn mirror(
    doc: &mut CadDocument,
    batch: &mut Batch,
    ids: Vec<Handle>,
    [a, b]: [Point; 2],
    keep: bool,
) -> Result<Vec<Handle>, String> {
    if ids.is_empty()
        || ids.len() > 1024
        || ids.iter().collect::<HashSet<_>>().len() != ids.len()
        || a == b
    {
        return Err("mirror needs 1..1024 distinct sources and two distinct axis points".into());
    }
    let transform = Transform::from_mirror_line(point(a), point(b));
    if transform.is_identity() {
        return Err("invalid mirror axis".into());
    }
    let ctx = DocDecodeCtx::from_doc(doc, None);
    let mirror_text = doc.header.mirror_text;
    let mut out = Vec::with_capacity(ids.len());
    for &h in &ids {
        let source = super::super::attributes::placement(doc, h)?;
        let cost = weight(doc, batch, source)?;
        let mut image = source.clone();
        let styled = TextSource { doc: &*doc, decode: &ctx };
        let options = MirrorOptions {
            mirror_text,
            text_width: text_width(source, styled),
            ..MirrorOptions::default()
        };
        // An INSERT would hand its one width to every ATTRIB; each moves by its own.
        let attributes = as_insert_mut(&mut image).map(|ins| std::mem::take(&mut ins.attributes));
        image.apply_mirror_with_options(&transform, options);
        keep_left_anchor(source, &mut image, &transform);
        if let (Some(mut attributes), Some(ins)) = (attributes, as_insert_mut(&mut image)) {
            for a in &mut attributes {
                super::super::attributes::mirror_attribute(a, &transform, mirror_text, styled);
            }
            ins.attributes = attributes;
        }
        if keep {
            batch.reserve(1, cost)?;
            out.push(insert(doc, image)?);
        } else {
            replace(doc, h, image)?;
            batch.modified.insert(h);
            out.push(h);
        }
    }
    if keep {
        for (source, &image) in ids.into_iter().zip(&out) {
            batch.record_lineage(Op::Mirror, &[source], &[image]);
        }
    }
    Ok(out)
}

// Direct the ray away from the corner, toward the part the user wants to keep.
pub(super) fn ray(l: Line, vertex: P, pick: Option<Point>) -> Result<(Vec2, bool), String> {
    let u = (l.p1 - l.p0).normalize();
    let along = |p: P| (p - vertex).dot(u);
    let tol = 64. * f64::EPSILON * l.length();
    let side = match pick {
        Some([x, y]) => along(P::new(x, y)),
        None if along(l.p0) >= -tol => 1.,
        None if along(l.p1) <= tol => -1.,
        None => return Err("AMBIGUOUS_CORNER: specify picks on both retained sides".into()),
    };
    if !side.is_finite() || (pick.is_some() && side.abs() <= tol) {
        return Err("ambiguous corner pick".into());
    }
    Ok(if side > 0. { (u, true) } else { (-u, false) })
}

pub(super) struct CornerOpts<'a> {
    pub(super) picks: Option<[Point; 2]>,
    pub(super) radius: f64,
    pub(super) bevel: Option<f64>,
    pub(super) layer: Option<&'a str>,
}

/// The properties of the connector between two sources that stay separate objects. They come from
/// the first one.
pub(super) fn connector_common(
    doc: &CadDocument,
    sources: [&EntityType; 2],
    layer: Option<&str>,
) -> Result<EntityCommon, CadError> {
    let two_lines = sources.iter().all(|e| matches!(e, EntityType::Line(_)));
    // The connector between two LINEs has always gone on any existing layer, also a locked one,
    // and requests written for that keep working. A connector with an ARC is new in this series
    // and refuses a locked layer, as a LINE merged into a polyline does.
    let resolve = if two_lines { super::existing_layer } else { super::writable_layer };
    let target_layer = layer.map(|name| resolve(doc, name)).transpose()?;
    if (target_layer.is_none() && sources[0].common().layer != sources[1].common().layer)
        || sources
            .iter()
            .any(|e| crate::geometry_core::extrusion_thickness(e) != 0.)
    {
        return Err(CadError::invalid_args(if two_lines {
            "connector requires two unextruded lines on the same layer"
        } else {
            "connector requires unextruded arcs or lines on the same layer"
        }));
    }
    let mut common = sources[0].common().clone();
    if let Some((name, handle)) = target_layer {
        common.layer = name;
        common.layer_handle = Some(handle);
    }
    // A connector is not a copy of either source, so it does not take the data of one of them.
    common.extended_data = Default::default();
    Ok(common)
}

pub(super) fn corner(
    doc: &mut CadDocument,
    batch: &mut Batch,
    ids: [Handle; 2],
    opts: CornerOpts<'_>,
) -> Result<Option<Handle>, String> {
    let CornerOpts { picks, radius, bevel, layer } = opts;
    let source = |h: Handle| corner_target(doc, h).map_err(|e| e.message().to_owned());
    let sources = [source(ids[0])?, source(ids[1])?];
    // A LINE is stored in drawing coordinates, also with the extrusion (0,0,-1).
    let line_of = |e: &EntityType| line(below::from_above(e).as_ref().unwrap_or(e));
    let lines = [line_of(sources[0])?, line_of(sources[1])?];
    let vertex = crossing(lines[0], lines[1]).ok_or("no unique corner")?;
    let (u, first) = ray(lines[0], vertex, picks.map(|p| p[0]))?;
    let (v, second) = ray(lines[1], vertex, picks.map(|p| p[1]))?;
    let cross = u.cross(v);
    if cross.abs() <= 64. * f64::EPSILON
        || radius < 0.
        || bevel.is_some_and(|d| d <= 0. || radius <= 0.)
    {
        return Err("invalid corner angle, radius or chamfer distance".into());
    }
    let mut connector = None;
    let mut ends = [vertex; 2];
    if radius > 0. {
        let common = connector_common(doc, sources, layer).map_err(|e| e.message().to_owned())?;
        batch.reserve(1, 1)?;
        let mut shape = if let Some(distance2) = bevel {
            ends = [vertex + u * radius, vertex + v * distance2];
            segment(sources[0], Line::new(ends[0], ends[1]))?
        } else {
            // Intersect the two inward parallels. Their normal offsets give
            // the tangent points without approximating the arc with chords.
            let a = u.turn_90() * (radius * cross.signum());
            let b = v.turn_90() * (-radius * cross.signum());
            let center = crossing(translated(lines[0], a), translated(lines[1], b))
                .ok_or("unrepresentable fillet center")?;
            ends = [center - a, center - b];
            let mut angles =
                [(-a).angle(), (-b).angle()].map(|x| x.rem_euclid(std::f64::consts::TAU));
            if cross > 0. {
                angles.swap(0, 1);
            }
            EntityType::Arc(Arc::from_center_radius_angles(
                point(coords(center)),
                radius,
                angles[0],
                angles[1],
            ))
        };
        *shape.common_mut() = common;
        connector = Some(shape);
    }
    let mut parts = Vec::new();
    for (i, (dir, change_start)) in [(u, first), (v, second)].into_iter().enumerate() {
        let mut l = lines[i];
        let far = if change_start { l.p1 } else { l.p0 };
        let residual = (far - ends[i]).dot(dir);
        if !residual.is_finite()
            || residual <= 64. * f64::EPSILON * l.length()
            || (radius > 0. && ends[i] == vertex)
        {
            return Err("corner exceeds available line or coordinate precision".into());
        }
        if change_start {
            l.p0 = ends[i]
        } else {
            l.p1 = ends[i]
        }
        parts.push(segment(sources[i], l)?);
    }
    for (id, part) in ids.into_iter().zip(parts) {
        replace(doc, id, part)?;
        batch.modified.insert(id);
    }
    connector.map(|e| insert(doc, e)).transpose()
}
