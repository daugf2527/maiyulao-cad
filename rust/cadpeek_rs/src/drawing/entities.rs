use super::{
    dimensions::{dimension, DimensionPlacement},
    schema::{Item, Point, Shape},
};
use crate::expander::{insert_entity, resolve_block_record};
use acadrust::{
    tables::BlockRecord, CadDocument, EntityType, Handle, LwPolyline, Vector2, Vector3,
};

pub(super) fn point([x, y]: Point) -> Vector3 {
    Vector3::new(x, y, 0.)
}

pub(super) fn positive(v: f64, field: &str) -> Result<f64, String> {
    if v > 0. && v.is_finite() {
        Ok(v)
    } else {
        Err(format!("{field} must be positive"))
    }
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.encode_utf16().count() <= 255
        && !name.contains(|c: char| c.is_control() || r#"<>/\":;?*|,=`"#.contains(c))
}

pub(super) fn block_record(
    doc: &mut CadDocument,
    name: &str,
    anonymous: bool,
) -> Result<Handle, String> {
    let mut record = BlockRecord::new(name);
    record.handle = doc.allocate_handle();
    record.block_entity_handle = doc.allocate_handle();
    record.block_end_handle = doc.allocate_handle();
    record.flags.anonymous = anonymous;
    record.units = doc.header.insertion_units;
    let handle = record.handle;
    doc.block_records.add(record).map_err(|e| e.to_string())?;
    Ok(handle)
}

fn polyline(points: Vec<Point>, closed: bool) -> Result<EntityType, String> {
    if points.len() < if closed { 3 } else { 2 }
        || points.windows(2).any(|p| p[0] == p[1])
        || (closed && points.first() == points.last())
    {
        return Err(
            "invalid polyline vertices (use closed instead of repeating the first point)".into(),
        );
    }
    let mut poly = LwPolyline::from_points(
        points
            .into_iter()
            .map(|[x, y]| Vector2::new(x, y))
            .collect(),
    );
    if closed {
        poly.close();
    }
    Ok(EntityType::LwPolyline(poly))
}

pub(super) fn add_item(
    doc: &mut CadDocument,
    item: Item,
    owner: Option<Handle>,
    index: usize,
) -> Result<Handle, String> {
    let layer = item.layer.unwrap_or_else(|| "0".into());
    let layer = doc
        .layers
        .get(&layer)
        .ok_or_else(|| format!("unknown layer {layer}"))?
        .name
        .clone();
    use Shape::*;
    let mut e = match item.shape {
        Point { at } => EntityType::Point(acadrust::entities::Point::at(point(at))),
        Line { from, to } => {
            if from == to {
                return Err("zero-length line".into());
            }
            EntityType::Line(acadrust::Line::from_points(point(from), point(to)))
        }
        Rect {
            from: [x, y],
            to: [u, v],
        } => polyline(vec![[x, y], [u, y], [u, v], [x, v]], true)?,
        Polyline {
            points,
            closed,
            bulges,
        } => {
            let mut e = polyline(points, closed)?;
            if let (EntityType::LwPolyline(p), Some(bs)) = (&mut e, bulges) {
                if bs.len() != p.vertices.len() || (!closed && bs.last() != Some(&0.)) {
                    return Err("bulges must match vertices; open last bulge must be zero".into());
                }
                for (v, b) in p.vertices.iter_mut().zip(bs) {
                    v.bulge = b;
                }
            }
            e
        }
        Circle { center, radius } => {
            EntityType::Circle(acadrust::entities::Circle::from_center_radius(
                point(center),
                positive(radius, "radius")?,
            ))
        }
        Arc {
            center,
            radius,
            start_deg,
            end_deg,
        } => {
            let sweep = (end_deg - start_deg).abs();
            if !(sweep > 0. && sweep < 360.) {
                return Err(
                    "arc angles must differ by less than one turn (use circle for 360 degrees)"
                        .into(),
                );
            }
            EntityType::Arc(acadrust::entities::Arc::from_center_radius_angles(
                point(center),
                positive(radius, "radius")?,
                start_deg.rem_euclid(360.).to_radians(),
                end_deg.rem_euclid(360.).to_radians(),
            ))
        }
        Text {
            at,
            value,
            height,
            rotation_deg,
            justify,
        } => {
            if value.trim().is_empty()
                || value.contains(char::is_control)
                || value.encode_utf16().count() > 255
            {
                return Err("text requires 1..255 printable UTF-16 units".into());
            }
            let mut t = acadrust::Text::with_value(value, point(at))
                .with_height(positive(height, "height")?)
                .with_rotation(rotation_deg.rem_euclid(360.).to_radians());
            if let Some(j) = justify {
                super::properties::justify(&mut t, &j)?;
            }
            EntityType::Text(t)
        }
        Attdef {
            tag,
            at,
            height,
            default,
            prompt,
            rotation_deg,
            invisible,
        } => {
            if owner.is_none() || !valid_name(&tag) || tag.contains(char::is_whitespace) {
                return Err("attdef requires a block and a nonempty tag without spaces".into());
            }
            let prompt = prompt.unwrap_or_else(|| tag.clone());
            super::properties::check_text(&prompt)?;
            if !default.is_empty() {
                super::properties::check_text(&default)?;
            }
            let mut def = acadrust::entities::AttributeDefinition::new(tag, prompt, default)
                .with_position(point(at))
                .with_height(positive(height, "height")?)
                .with_rotation_degrees(rotation_deg.rem_euclid(360.));
            def.set_invisible(invisible);
            // A left/baseline ATTDEF has only an insertion point (DXF 72=74=0).
            def.alignment_point = Vector3::ZERO;
            EntityType::AttributeDefinition(def)
        }
        Insert {
            block,
            attributes,
            at,
            rotation_deg,
            scale,
        } => {
            if !valid_name(&block) {
                return Err(format!("invalid block {block}"));
            }
            let name = &resolve_block_record(doc, &block)
                .ok_or("unknown block")?
                .name;
            let scale = positive(scale.unwrap_or(1.), "scale")?;
            let mut reference = acadrust::entities::Insert::new(name, point(at))
                .with_uniform_scale(scale)
                .with_rotation(rotation_deg.rem_euclid(360.).to_radians());
            if reference.x_scale() != scale {
                return Err("scale is below the CAD writer minimum".into());
            }
            super::attributes::attach(doc, &mut reference, attributes)?;
            insert_entity(reference)
        }
        Ellipse {
            center,
            major_axis,
            ratio,
        } => super::curves::ellipse(center, major_axis, ratio)?,
        Spline {
            degree,
            control_points,
        } => super::curves::spline(degree, control_points)?,
        Hatch {
            points,
            holes,
            pattern,
            pattern_scale,
            pattern_angle,
            origin,
        } => {
            let mut hatch = super::curves::hatch(points, holes)?;
            if let EntityType::Hatch(h) = &mut hatch {
                super::properties::pattern(
                    h,
                    doc.header.insertion_units,
                    pattern.as_deref(),
                    pattern_scale,
                    pattern_angle,
                    origin,
                )?;
            }
            hatch
        }
        Mtext {
            at,
            value,
            height,
            width,
            rotation_deg,
        } => {
            if value.trim().is_empty()
                || value.encode_utf16().count() > 16384
                || value.chars().any(|c| c.is_control() && c != '\n')
            {
                return Err("invalid multiline text".into());
            }
            let content = value
                .replace('\\', "\\\\")
                .replace('{', "\\{")
                .replace('}', "\\}")
                .replace('\n', "\\P");
            let mut m = acadrust::entities::MText::with_value(content, point(at))
                .with_height(positive(height, "height")?)
                .with_width(positive(width, "width")?);
            m.rotation = rotation_deg.rem_euclid(360.).to_radians();
            EntityType::MText(Box::new(m))
        }
        Leader {
            points,
            style,
            arrow,
        } => {
            let style = doc
                .dim_styles
                .get(style.as_deref().unwrap_or("Standard"))
                .ok_or("missing leader dimension style")?;
            if !(2..=4096).contains(&points.len()) || points.windows(2).any(|w| w[0] == w[1]) {
                return Err("invalid leader vertices".into());
            }
            let mut leader =
                acadrust::entities::Leader::from_vertices(points.into_iter().map(point).collect())
                    .with_dimension_style(&style.name)
                    .with_arrow(arrow.unwrap_or(true))
                    .with_creation_type(acadrust::entities::LeaderCreationType::NoAnnotation);
            leader.text_height = style.dimtxt;
            leader.arrow_size = style.dimasz;
            EntityType::Leader(leader)
        }
        Multileader {
            points,
            at,
            value,
            height,
            arrow_size,
        } => {
            super::properties::check_text(&value)?;
            if !(1..=32).contains(&points.len())
                || points.contains(&at)
                || value.contains(['\\', '{', '}'])
            {
                return Err("expected 1..32 tips and plain multileader text".into());
            }
            let mut builder = acadrust::entities::MultiLeaderBuilder::new()
                .text(&value, point([at[0] + height * 0.4, at[1]]))
                .text_height(positive(height, "height")?)
                .arrowhead_size(positive(arrow_size.unwrap_or(height), "arrow_size")?)
                .landing(false)
                .dogleg_length(0.);
            for tip in points {
                builder = builder.leader_line(vec![point(tip), point(at)])
            }
            let mut ml = builder.build();
            ml.context.content_base_point = point(at);
            ml.context.leader_roots[0].connection_point = point(at);
            ml.context.leader_roots[0].landing_distance = 0.;
            EntityType::MultiLeader(Box::new(ml))
        }
        Table {
            at,
            cells,
            row_height,
            column_width,
        } => {
            let cols = cells.first().map_or(0, Vec::len);
            if cols == 0
                || cells.len().saturating_mul(cols) > 4096
                || cells.iter().any(|r| r.len() != cols)
            {
                return Err("expected rectangular table up to 4096 cells".into());
            }
            let mut table = acadrust::entities::TableBuilder::new(cells.len(), cols)
                .at(point(at))
                .column_width(positive(column_width, "column_width")?)
                .row_height(positive(row_height, "row_height")?);
            for (i, row) in cells.iter().enumerate() {
                for (j, s) in row.iter().enumerate() {
                    super::properties::check_text(s)?;
                    table = table.cell_text(i, j, s);
                }
            }
            EntityType::Table(Box::new(table.build()))
        }
        Dimension {
            vertex,
            text_override,
            mode,
            style,
            from,
            to,
            axis,
            offset,
            rotation_deg,
            dim_line_point,
            text_middle_point,
        } => dimension(
            doc,
            mode,
            vertex,
            from,
            to,
            axis,
            DimensionPlacement {
                offset,
                rotation_deg,
                dim_line_point,
                text_middle_point,
            },
            index,
            &layer,
            style.as_deref().unwrap_or("Standard"),
            text_override,
        )?,
    };
    super::properties::apply(doc, &mut e, item.lineweight, item.color, item.linetype)?;
    e.common_mut().layer = layer;
    if let Some(h) = owner {
        e.common_mut().owner_handle = h;
    }
    doc.add_entity(e).map_err(|e| e.to_string())
}
