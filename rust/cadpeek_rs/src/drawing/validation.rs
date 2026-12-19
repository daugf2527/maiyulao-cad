use crate::expander::as_insert;
use acadrust::{CadDocument, EntityType, Vector3};

fn same_geometry(doc: &CadDocument, read: &CadDocument, a: &EntityType, b: &EntityType) -> bool {
    use EntityType::*;
    let near = |x: f64, y: f64| (x - y).abs() <= 1e-10 * x.abs().max(y.abs()).max(1.);
    let pt = |x: Vector3, y: Vector3| near(x.x, y.x) && near(x.y, y.y);
    if let (Some(x), Some(y)) = (as_insert(a), as_insert(b)) {
        return crate::writeback::same_attributes(a, b)
            && x.block_name == y.block_name
            && pt(x.insert_point, y.insert_point)
            && near(x.rotation, y.rotation)
            && near(x.x_scale(), y.x_scale())
            && near(x.y_scale(), y.y_scale());
    }
    match (a, b) {
        (AttributeDefinition(_), AttributeDefinition(_)) => crate::writeback::same_attributes(a, b),
        (Point(_), Point(_))
        | (Leader(_), Leader(_))
        | (MultiLeader(_), MultiLeader(_))
        | (Table(_), Table(_))
        | (Ellipse(_), Ellipse(_))
        | (Hatch(_), Hatch(_))
        | (Spline(_), Spline(_)) => crate::writeback::same_geometry_payload(a, b),
        (Wipeout(x), Wipeout(y)) => {
            let norm = |w: &acadrust::entities::Wipeout| {
                let mut vs = w.world_boundary_vertices();
                if let &[first, .., last] = vs.as_slice() {
                    if pt(first, last) {
                        vs.pop();
                    }
                }
                vs
            };
            let vx = norm(x);
            let vy = norm(y);
            vx.len() == vy.len()
                && x.clip_type == y.clip_type
                && x.flags == y.flags
                && vx.iter().zip(&vy).all(|(p, q)| pt(*p, *q))
        }
        (Viewport(x), Viewport(y)) => {
            x.id == y.id
                && x.is_locked() == y.is_locked()
                && pt(x.center, y.center)
                && near(x.width, y.width)
                && near(x.height, y.height)
                && pt(x.view_center, y.view_center)
                && near(x.view_height, y.view_height)
        }
        (Line(x), Line(y)) => pt(x.start, y.start) && pt(x.end, y.end),
        (Circle(x), Circle(y)) => pt(x.center, y.center) && near(x.radius, y.radius),
        (Arc(x), Arc(y)) => {
            pt(x.center, y.center)
                && near(x.radius, y.radius)
                && near(x.start_angle, y.start_angle)
                && near(x.end_angle, y.end_angle)
        }
        (LwPolyline(x), LwPolyline(y)) => {
            x.is_closed == y.is_closed
                && x.vertices.len() == y.vertices.len()
                && x.vertices.iter().zip(&y.vertices).all(|(p, q)| {
                    near(p.location.x, q.location.x)
                        && near(p.location.y, q.location.y)
                        && near(p.bulge, q.bulge)
                })
        }
        (Text(x), Text(y)) => {
            x.value == y.value
                && x.horizontal_alignment == y.horizontal_alignment
                && x.vertical_alignment == y.vertical_alignment
                && x.alignment_point
                    .is_none_or(|p| y.alignment_point.is_some_and(|q| pt(p, q)))
                && pt(x.insertion_point, y.insertion_point)
                && near(x.height, y.height)
                && near(x.rotation, y.rotation)
        }
        (Dimension(x), Dimension(y)) => match (x.as_ref(), y.as_ref()) {
            (
                acadrust::entities::Dimension::Linear(x),
                acadrust::entities::Dimension::Linear(y),
            ) => {
                doc.block_records
                    .get(&x.base.block_name)
                    .zip(read.block_records.get(&y.base.block_name))
                    .is_some_and(|(a, b)| a.handle == b.handle)
                    && x.base.style_name == y.base.style_name
                    && x.base.text_override().unwrap_or("<>")
                        == y.base.text_override().unwrap_or("<>")
                    && x.base.text_user_positioned == y.base.text_user_positioned
                    && pt(x.base.text_middle_point, y.base.text_middle_point)
                    && pt(x.first_point, y.first_point)
                    && pt(x.second_point, y.second_point)
                    && pt(x.definition_point, y.definition_point)
                    && near(x.rotation, y.rotation)
            }
            _ => {
                use acadrust::entities::Dimension as D;
                let witnesses = match (x.as_ref(), y.as_ref()) {
                    (D::Angular3Pt(a), D::Angular3Pt(b)) => {
                        pt(a.angle_vertex, b.angle_vertex)
                            && pt(a.first_point, b.first_point)
                            && pt(a.second_point, b.second_point)
                            && pt(a.definition_point, b.definition_point)
                    }
                    (D::Aligned(a), D::Aligned(b)) => {
                        pt(a.first_point, b.first_point)
                            && pt(a.second_point, b.second_point)
                            && pt(a.definition_point, b.definition_point)
                    }
                    (D::Radius(a), D::Radius(b)) => {
                        pt(a.angle_vertex, b.angle_vertex)
                            && pt(a.definition_point, b.definition_point)
                            && near(a.leader_length, b.leader_length)
                    }
                    (D::Diameter(a), D::Diameter(b)) => {
                        pt(a.angle_vertex, b.angle_vertex)
                            && pt(a.definition_point, b.definition_point)
                            && near(a.leader_length, b.leader_length)
                    }
                    _ => false,
                };
                witnesses
                    && near(x.measurement(), y.measurement())
                    && x.base().style_name == y.base().style_name
                    && x.base().text_override().unwrap_or("<>")
                        == y.base().text_override().unwrap_or("<>")
                    && pt(x.base().text_middle_point, y.base().text_middle_point)
                    && doc
                        .block_records
                        .get(&x.base().block_name)
                        .zip(read.block_records.get(&y.base().block_name))
                        .is_some_and(|(a, b)| a.handle == b.handle)
            }
        },
        (MText(x), MText(y)) => {
            x.value == y.value
                && pt(x.insertion_point, y.insertion_point)
                && near(x.height, y.height)
                && near(x.rectangle_width, y.rectangle_width)
                && near((x.rotation - y.rotation).sin(), 0.)
                && (x.rotation - y.rotation).cos() > 0.
        }
        (Solid(x), Solid(y)) => {
            pt(x.first_corner, y.first_corner)
                && pt(x.second_corner, y.second_corner)
                && pt(x.third_corner, y.third_corner)
                && pt(x.fourth_corner, y.fourth_corner)
        }
        _ => false,
    }
}

pub(super) fn verify(doc: &CadDocument, read: &CadDocument) -> Result<(), String> {
    super::parameters::verify(doc, read)?;
    if read.version != doc.version
        || read.header.insertion_units != doc.header.insertion_units
        || doc.layers.iter().any(|l| {
            read.layers.get(&l.name).is_none_or(|r| {
                r.color != l.color
                    || r.line_weight != l.line_weight
                    || !r.line_type.eq_ignore_ascii_case(&l.line_type)
                    || r.is_plottable != l.is_plottable
            })
        })
    {
        return Err("Drawing readback changed version, units or layers".into());
    }
    verify_settings(doc, read)?;
    for lt in doc.line_types.iter().filter(|l| !l.elements.is_empty()) {
        let saved = read.line_types.get(&lt.name).ok_or("missing line type")?;
        if lt.elements.len() != saved.elements.len()
            || lt
                .elements
                .iter()
                .zip(&saved.elements)
                .any(|(a, b)| (a.length - b.length).abs() > 1e-12 * a.length.abs())
        {
            return Err(format!("line type changed: {}", lt.name));
        }
    }
    let by_handle: std::collections::HashMap<_, _> =
        read.block_records.iter().map(|b| (b.handle, b)).collect();
    for block in doc
        .block_records
        .iter()
        .filter(|b| !b.entity_handles.is_empty())
    {
        let other = by_handle
            .get(&block.handle)
            .filter(|b| {
                if block.flags.anonymous {
                    b.name.starts_with("*D")
                } else {
                    b.name == block.name
                }
            })
            .ok_or_else(|| format!("Missing block {}", block.name))?;
        if block.entity_handles.len() != other.entity_handles.len() {
            return Err(format!("Changed entity count in {}", block.name));
        }
        if !block.flags.anonymous {
            let near = |x: f64, y: f64| (x - y).abs() <= 1e-10 * x.abs().max(y.abs()).max(1.);
            if !near(block.base_point.x, other.base_point.x)
                || !near(block.base_point.y, other.base_point.y)
            {
                return Err(format!("Changed base_point in {}", block.name));
            }
        }
        for &h in &block.entity_handles {
            let a = doc.get_entity(h).ok_or("missing source entity")?;
            let b = read
                .get_entity(h)
                .ok_or_else(|| format!("Missing entity {h}"))?;
            fn lt(s: &str) -> &str {
                if s.is_empty() {
                    "ByLayer"
                } else {
                    s
                }
            }
            if b.common().owner_handle != other.handle
                || a.common().layer != b.common().layer
                || a.common().line_weight != b.common().line_weight
                || a.common().color != b.common().color
                || !lt(&a.common().linetype).eq_ignore_ascii_case(lt(&b.common().linetype))
                || !same_geometry(doc, read, a, b)
            {
                return Err(format!(
                    "Drawing readback mismatch at {h} in {}",
                    block.name
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn verify_settings(doc: &CadDocument, read: &CadDocument) -> Result<(), String> {
    use acadrust::objects::ObjectType;
    let near = |a: f64, b: f64| (a - b).abs() <= 1e-12 * a.abs().max(b.abs()).max(1.);
    if doc.header.point_display_mode != read.header.point_display_mode
        || !near(doc.header.point_display_size, read.header.point_display_size)
    {
        return Err("point display settings changed".into());
    }
    if doc.wipeout_frame() != read.wipeout_frame() {
        return Err("wipeout frame setting changed".into());
    }
    for style in doc.dim_styles.iter() {
        let saved = read
            .dim_styles
            .get(&style.name)
            .ok_or("missing dimension style")?;
        if !near(style.dimtxt, saved.dimtxt)
            || !near(style.dimasz, saved.dimasz)
            || !near(style.dimtsz, saved.dimtsz)
            || !near(style.dimexe, saved.dimexe)
            || !near(style.dimexo, saved.dimexo)
            || !near(style.dimgap, saved.dimgap)
            || style.dimdec != saved.dimdec
            || style.dimadec != saved.dimadec
        {
            return Err(format!("dimension style changed: {}", style.name));
        }
    }
    for obj in doc.objects.values() {
        if let ObjectType::Layout(l) = obj {
            if l.viewports.is_empty() {
                continue;
            }
            let saved = read
                .objects
                .values()
                .find_map(|o| match o {
                    ObjectType::Layout(v) if v.name == l.name => Some(v),
                    _ => None,
                })
                .ok_or("layout missing")?;
            if !near(l.paper_width, saved.paper_width)
                || !near(l.paper_height, saved.paper_height)
                || l.plot_paper_units != saved.plot_paper_units
                || l.plot_type != saved.plot_type
                || l.plot_rotation != saved.plot_rotation
                || l.plot_style_sheet != saved.plot_style_sheet
                || l.plot_flags.print_lineweights != saved.plot_flags.print_lineweights
                || l.plot_flags.plot_plot_styles != saved.plot_flags.plot_plot_styles
                || !near(l.plot_origin_x, saved.plot_origin_x)
                || !near(l.plot_origin_y, saved.plot_origin_y)
                || !near(l.plot_scale_numerator, saved.plot_scale_numerator)
                || !near(l.plot_scale_denominator, saved.plot_scale_denominator)
                || l.block_record != saved.block_record
            {
                return Err(format!("layout settings changed: {}", l.name));
            }
        }
    }
    for e in doc
        .entities()
        .filter(|e| matches!(e, EntityType::Viewport(_)))
    {
        let saved = read
            .get_entity(e.common().handle)
            .ok_or("viewport missing")?;
        if !same_geometry(doc, read, e, saved) {
            return Err("viewport changed".into());
        }
    }
    Ok(())
}
