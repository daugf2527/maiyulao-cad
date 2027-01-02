use super::{
    schema::{Item, Point, Shape},
};
use crate::expander::{insert_entity, resolve_block_record};
use acadrust::{
    entities::multileader::{MultiLeader, TextAlignmentType, TextAttachmentPointType, TextAttachmentType},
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

pub(super) fn non_negative(v: f64, field: &str) -> Result<f64, String> {
    if v >= 0. && v.is_finite() {
        Ok(v)
    } else {
        Err(format!("{field} must be finite and non-negative"))
    }
}

/// The space between the lines of a leader and its text, in text heights.
const TEXT_GAP: f64 = 0.4;

/// Put the text of a leader whose lines end at its base point beside that point. It continues the
/// lines, so it is on their left when every tip is on the right.
fn text_beside_lines(ml: &mut MultiLeader, on_left: bool) {
    let (corner, align, side) = if on_left {
        (TextAttachmentPointType::TopRight, TextAlignmentType::Right, -1.)
    } else {
        (TextAttachmentPointType::TopLeft, TextAlignmentType::Left, 1.)
    };
    // AutoCAD draws the text from this corner. The builder leaves it at the center.
    (ml.text_attachment_point, ml.text_alignment) = (corner, align);
    // The builder attaches the lines to the middle of the whole text. With more than one line,
    // AutoCAD would put that middle at the lines and move the text down. The middle of the first
    // line is where they end below, for one line as well, where both are the same place, as in
    // AutoCAD's Standard style. So the place never depends on the first words, and `set` with
    // `value` can give any new leader more lines or fewer.
    let at = TextAttachmentType::MiddleOfTopLine;
    (ml.text_left_attachment, ml.text_right_attachment) = (at, at);
    (ml.context.text_left_attachment, ml.context.text_right_attachment) = (at, at);
    let c = &mut ml.context;
    (c.text_attachment_point, c.text_alignment) = (corner, align);
    c.landing_gap = c.text_height * TEXT_GAP;
    // Attached at the middle of its first line, so the top of the text is half the height of a
    // line above the lines.
    let by = Vector3::new(side * c.landing_gap, c.text_height * 0.5, 0.);
    c.text_location = c.content_base_point + by;
    for root in &mut c.leader_roots {
        root.direction = Vector3::new(side, 0., 0.);
    }
}

fn canonical_text_style_name(doc: &CadDocument, name: &str) -> String {
    doc.text_styles
        .get(name)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| name.to_owned())
}

fn resolve_text_style_name(doc: &CadDocument, requested: Option<&str>) -> Result<String, String> {
    if let Some(name) = requested {
        let style = doc
            .text_styles
            .get(name)
            .ok_or_else(|| format!("unknown text style {name}"))?;
        Ok(style.name.clone())
    } else {
        Ok(canonical_text_style_name(doc, "Standard"))
    }
}

fn resolve_named_style_handle(doc: &CadDocument, dict_name: &str, primary: &str) -> Option<Handle> {
    let acadrust::objects::ObjectType::Dictionary(root) =
        doc.objects.get(&doc.header.named_objects_dict_handle)?
    else {
        return None;
    };
    let styles_handle = root.get(dict_name)?;
    let acadrust::objects::ObjectType::Dictionary(styles) = doc.objects.get(&styles_handle)? else {
        return None;
    };
    styles
        .get(primary)
        .or_else(|| styles.get("Standard"))
        .filter(|h| !h.is_null())
}

fn resolve_default_mleader_style_handle(doc: &CadDocument) -> Option<Handle> {
    resolve_named_style_handle(
        doc,
        "ACAD_MLEADERSTYLE",
        &doc.header.current_mleader_style_name,
    )
}

fn resolve_default_text_style_handle(doc: &CadDocument) -> Option<Handle> {
    doc.text_styles
        .get("Standard")
        .map(|s| s.handle)
        .filter(|h| !h.is_null())
        .or_else(|| {
            (!doc.header.current_text_style_handle.is_null())
                .then_some(doc.header.current_text_style_handle)
        })
}

struct TableBuildSpec {
    at: Point,
    cells: Vec<Vec<String>>,
    row_height: Option<f64>,
    row_heights: Option<Vec<f64>>,
    column_width: Option<f64>,
    column_widths: Option<Vec<f64>>,
    text_height: Option<f64>,
    style: Option<String>,
}

impl TableBuildSpec {
    fn from_shape(shape: Shape) -> Option<Self> {
        let Shape::Table {
            at,
            cells,
            row_height,
            row_heights,
            column_width,
            column_widths,
            text_height,
            style,
        } = shape
        else {
            return None;
        };
        Some(Self {
            at,
            cells,
            row_height,
            row_heights,
            column_width,
            column_widths,
            text_height,
            style,
        })
    }
}

/// Whether [`build_table_entity`] takes a `rows` × `cols` grid: no empty side and at most
/// [`MAX_TABLE_CELLS`](super::MAX_TABLE_CELLS) cells. `decompile()` asks the same question of
/// each ACAD_TABLE before replaying it, so both sides count cells one way (#1448).
pub(crate) fn accepts_table_grid(rows: usize, cols: usize) -> bool {
    rows > 0 && cols > 0 && rows.checked_mul(cols).is_some_and(|n| n <= super::MAX_TABLE_CELLS)
}

#[test]
fn table_grid_rule_counts_rows_times_columns_without_overflow() {
    for (rows, cols) in [(1, 1), (64, 64), (1, 4096), (4096, 1), (2, 2048)] {
        assert!(accepts_table_grid(rows, cols), "{rows}x{cols}");
    }
    // Empty sides, one cell past the limit, and products that would wrap a usize are refused.
    for (rows, cols) in [(0, 1), (1, 0), (65, 64), (1, 4097), (4097, 1), (usize::MAX, 2), (2, usize::MAX / 2 + 1)] {
        assert!(!accepts_table_grid(rows, cols), "{rows}x{cols}");
    }
}

fn build_table_entity(doc: &CadDocument, spec: TableBuildSpec) -> Result<EntityType, String> {
    use acadrust::entities::table::{CellStyle, CellStylePropertyFlags as P, CellStyleType};

    let cols = spec.cells.first().map_or(0, Vec::len);
    if !accepts_table_grid(spec.cells.len(), cols) || spec.cells.iter().any(|r| r.len() != cols) {
        return Err(format!("expected rectangular table up to {} cells", super::MAX_TABLE_CELLS));
    }
    let rows = spec.cells.len();
    let heights = match (spec.row_height, spec.row_heights) {
        (Some(h), None) => vec![positive(h, "row_height")?; rows],
        (None, Some(hs)) => {
            if hs.len() != rows {
                return Err("row_heights length must match table row count".into());
            }
            hs.into_iter()
                .map(|h| positive(h, "row_heights"))
                .collect::<Result<Vec<_>, _>>()?
        }
        (None, None) => return Err("table requires row_height or row_heights".into()),
        (Some(_), Some(_)) => {
            return Err("use either row_height or row_heights on table, not both".into());
        }
    };
    // Defaults for text and margins fit the lowest row, which is every row when they are equal.
    let row_height = heights.iter().copied().fold(f64::INFINITY, f64::min);
    let widths = match (spec.column_width, spec.column_widths) {
        (Some(w), None) => vec![positive(w, "column_width")?; cols],
        (None, Some(ws)) => {
            if ws.len() != cols {
                return Err("column_widths length must match table column count".into());
            }
            ws.into_iter()
                .map(|w| positive(w, "column_widths"))
                .collect::<Result<Vec<_>, _>>()?
        }
        (None, None) => return Err("table requires column_width or column_widths".into()),
        (Some(_), Some(_)) => {
            return Err("use either column_width or column_widths on table, not both".into());
        }
    };
    let min_col_w = widths.iter().copied().fold(f64::INFINITY, f64::min);
    let resolved_text_height = match spec.text_height {
        Some(h) => positive(h, "text_height")?,
        None => (row_height * 0.36).min(min_col_w * 0.16).max(row_height * 0.05),
    };
    let text_style_name = resolve_text_style_name(doc, spec.style.as_deref())?;
    let text_style_handle = doc
        .text_styles
        .get(&text_style_name)
        .map(|s| s.handle)
        .filter(|h| !h.is_null());

    let mut table = acadrust::entities::TableBuilder::new(rows, cols)
        .at(point(spec.at))
        .column_width(widths[0])
        .row_height(row_height);
    for (i, row) in spec.cells.iter().enumerate() {
        for (j, s) in row.iter().enumerate() {
            super::properties::check_optional_text(s).map_err(|e| e.message().to_owned())?;
            table = table.cell_text(i, j, s);
        }
    }
    let mut built = table.build();
    built.table_style_handle = resolve_named_style_handle(
        doc,
        "ACAD_TABLESTYLE",
        &doc.header.current_table_style_name,
    );
    for (col, w) in built.columns.iter_mut().zip(widths) {
        col.width = w;
    }
    for (row, h) in heights.into_iter().enumerate() {
        built.set_row_height(row, h);
    }
    let style_flags =
        P::ALIGNMENT | P::MARGIN_LEFT | P::MARGIN_TOP | P::MARGIN_RIGHT | P::MARGIN_BOTTOM;
    let cell_margin = (resolved_text_height * 0.35)
        .min(row_height * 0.15)
        .min(min_col_w * 0.1);
    let mut row_style = CellStyle::new();
    row_style.style_type = CellStyleType::Row;
    row_style.property_flags = style_flags;
    row_style.override_flags = style_flags.bits() as i32;
    row_style.content_format_override_flags = P::ALIGNMENT.bits() as i32;
    row_style.margin_override_flags = 1;
    row_style.alignment = 5;
    row_style.margin_left = cell_margin;
    row_style.margin_top = cell_margin;
    row_style.margin_right = cell_margin;
    row_style.margin_bottom = cell_margin;
    let override_flags = (P::TEXT_HEIGHT | P::TEXT_STYLE).bits() as i32;
    for row in &mut built.rows {
        row.style = Some(row_style.clone());
        for cell in &mut row.cells {
            for content in &mut cell.contents {
                content.format_override_flags |= override_flags;
                content.text_height = resolved_text_height;
                content.text_style_name.clone_from(&text_style_name);
                content.text_style_handle = text_style_handle;
            }
        }
    }
    Ok(EntityType::Table(Box::new(built)))
}

fn finalize_added_table(doc: &mut CadDocument, handle: Handle) -> Result<(), crate::CadError> {
    if matches!(doc.get_entity(handle), Some(EntityType::Table(_)))
        && !doc.refresh_table_block(handle)
    {
        return Err(crate::CadError::invalid_args(
            "failed to build table block geometry",
        ));
    }
    Ok(())
}

pub(super) fn encode_mtext_content(value: &str) -> Result<String, String> {
    if value.trim().is_empty()
        || value.encode_utf16().count() > 16384
        || value.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err("invalid multiline text".into());
    }
    Ok(escape_mtext_literal(value))
}

pub(crate) fn escape_mtext_literal(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('{', "\\{")
        .replace('}', "\\}")
        .replace('\n', "\\P")
}

/// A name `cad.Drawing` writes as a symbol-table record (layer, block, linetype,
/// text or dimension style): nonempty, no surrounding whitespace, within the
/// extended-name length, and free of the characters `audit --spec` checks, so a
/// record the Drawing creates never fails its own audit.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.encode_utf16().count() <= crate::writeback::spec_audit::SYMBOL_LEN_EXTNAMES
        && !name.contains(crate::writeback::spec_audit::is_illegal_symbol_char)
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

/// Segment widths of a `polyline`: one constant `width` or a `[start, end]`
/// pair per vertex, never both.
#[derive(Default)]
struct Widths {
    width: Option<f64>,
    widths: Option<Vec<[f64; 2]>>,
}

impl Widths {
    fn apply(self, poly: &mut LwPolyline) -> Result<(), crate::CadError> {
        use crate::CadError;
        match (self.width, self.widths) {
            (Some(_), Some(_)) => Err(CadError::invalid_args("polyline takes width or widths, not both")),
            (Some(w), None) => {
                poly.constant_width = non_negative(w, "width").map_err(CadError::invalid_args)?;
                Ok(())
            }
            (None, Some(ws)) => {
                if ws.len() != poly.vertices.len() {
                    return Err(CadError::invalid_args("widths must have one [start, end] pair per vertex"));
                }
                for (v, [s, e]) in poly.vertices.iter_mut().zip(ws) {
                    v.start_width = non_negative(s, "widths").map_err(CadError::invalid_args)?;
                    v.end_width = non_negative(e, "widths").map_err(CadError::invalid_args)?;
                }
                Ok(())
            }
            (None, None) => Ok(()),
        }
    }
}

pub(super) fn hatch_polyline(
    points: Vec<Point>,
    bulges: Vec<f64>,
) -> Result<EntityType, crate::CadError> {
    polyline(points, true, Some(bulges), Widths::default()).map_err(crate::CadError::invalid_args)
}

fn polyline(
    points: Vec<Point>,
    closed: bool,
    bulges: Option<Vec<f64>>,
    widths: Widths,
) -> Result<EntityType, String> {
    if let Some(bs) = &bulges {
        if bs.len() != points.len() || (!closed && bs.last() != Some(&0.)) {
            return Err("bulges must match vertices; open last bulge must be zero".into());
        }
    }
    // A two-vertex closed polyline can enclose an arc and chord or two
    // distinct arcs. Opposite bulges retrace the same path (including 0, 0).
    let two_vertex_loop = matches!(bulges.as_deref(), Some([a, b]) if *a != -*b);
    if points.len() < 2
        || (closed && points.len() == 2 && !two_vertex_loop)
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
    if let Some(bs) = bulges {
        for (v, b) in poly.vertices.iter_mut().zip(bs) {
            v.bulge = b;
        }
    }
    widths.apply(&mut poly).map_err(|e| e.message().to_owned())?;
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
    let layer_ref = doc
        .layers
        .get(&layer)
        .ok_or_else(|| format!("unknown layer {layer}"))?;
    if layer_ref.is_locked() {
        return Err(format!("locked layer {}", layer_ref.name));
    }
    let layer = layer_ref.name.clone();
    use Shape::*;
    let mut e = match item.shape {
        Point { at } => EntityType::Point(acadrust::entities::Point::at(point(at))),
        Wipeout {
            mut points,
            show_frame,
        } => {
            if points.len() >= 2 && points.first() == points.last() {
                points.pop();
            }
            let mut seen = std::collections::HashSet::with_capacity(points.len().min(4096));
            // Match coordinate equality for signed zero as well as ordinary finite values.
            let bits = |v: f64| if v == 0. { 0 } else { v.to_bits() };
            if !(3..=4096).contains(&points.len())
                || points
                    .iter()
                    .any(|&[x, y]| !x.is_finite() || !y.is_finite() || !seen.insert([bits(x), bits(y)]))
            {
                return Err("wipeout requires 3..4096 distinct finite boundary vertices".into());
            }
            let [min_x, min_y, max_x, max_y] = cad_kernel::entity_geom::hatch::loop_bbox(&points)
                .ok_or("wipeout boundary must enclose non-zero area")?;
            let twice_area = 2.0 * cad_kernel::contour_signed_area(&points);
            let width = max_x - min_x;
            let height = max_y - min_y;
            if !width.is_finite()
                || !height.is_finite()
                || !twice_area.is_finite()
                || width <= 1e-9
                || height <= 1e-9
                || twice_area.abs() <= 1e-9
            {
                return Err("wipeout boundary must enclose non-zero area".into());
            }
            let mut ring: Vec<Vector2> = points
                .into_iter()
                .map(|[x, y]| Vector2::new(x, y))
                .collect();
            ring.push(ring[0]);
            if let Some(show) = show_frame {
                doc.set_wipeout_frame(if show { 1 } else { 0 });
            }
            EntityType::Wipeout(Box::new(acadrust::entities::Wipeout::polygonal(&ring, 0.0)))
        }
        Line { from, to } => {
            if from == to {
                return Err("zero-length line".into());
            }
            EntityType::Line(acadrust::Line::from_points(point(from), point(to)))
        }
        Rect {
            from: [x, y],
            to: [u, v],
        } => polyline(vec![[x, y], [u, y], [u, v], [x, v]], true, None, Widths::default())?,
        Polyline {
            points,
            closed,
            bulges,
            width,
            widths,
        } => polyline(points, closed, bulges, Widths { width, widths })?,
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
            style,
            width_factor,
            oblique_deg,
            backward,
            upside_down,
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
            t.style = resolve_text_style_name(doc, style.as_deref())?;
            if let Some(j) = justify {
                super::properties::justify(&mut t, &j)?;
            }
            TextFormat { width_factor, oblique_deg, backward, upside_down }.apply(&mut t).map_err(|e| e.message().to_owned())?;
            EntityType::Text(Box::new(t))
        }
        Attdef {
            tag,
            at,
            height,
            default,
            prompt,
            rotation_deg,
            invisible,
            style,
        } => {
            let in_block = owner.is_some_and(|h| !super::layout_space::is_layout(doc, h));
            if !in_block || !valid_name(&tag) || tag.contains(char::is_whitespace) {
                return Err("attdef requires a block and a nonempty tag without spaces".into());
            }
            let prompt = prompt.unwrap_or_else(|| tag.clone());
            super::properties::check_text(&prompt)?;
            super::properties::check_optional_text(&default).map_err(|e| e.message().to_owned())?;
            let mut def = acadrust::entities::AttributeDefinition::new(tag, prompt, default)
                .with_position(point(at))
                .with_height(positive(height, "height")?)
                .with_rotation_degrees(rotation_deg.rem_euclid(360.));
            def.text_style = resolve_text_style_name(doc, style.as_deref())?;
            def.set_invisible(invisible);
            // A left/baseline ATTDEF has only an insertion point (DXF 72=74=0).
            def.alignment_point = Vector3::ZERO;
            EntityType::AttributeDefinition(Box::new(def))
        }
        Insert {
            block,
            attributes,
            at,
            rotation_deg,
            scale,
            scale_x,
            scale_y,
        } => {
            if !valid_name(&block) {
                return Err(format!("invalid block {block}"));
            }
            if scale.is_some() && (scale_x.is_some() || scale_y.is_some()) {
                return Err("use either scale or scale_x/scale_y on insert, not both".into());
            }
            let name = &resolve_block_record(doc, &block)
                .ok_or("unknown block")?
                .name;
            const WRITER_SCALE_EPSILON: f64 = 1e-12;
            let below_minimum = |v: f64| v.abs() < WRITER_SCALE_EPSILON;
            let (sx, sy) = if scale_x.is_some() || scale_y.is_some() {
                let sx = scale_x.unwrap_or(1.);
                let sy = scale_y.unwrap_or(1.);
                if !sx.is_finite() || !sy.is_finite() || below_minimum(sx) || below_minimum(sy) {
                    return Err(
                        "scale_x and scale_y must be finite and above the writer minimum".into(),
                    );
                }
                (sx, sy)
            } else {
                let s = positive(scale.unwrap_or(1.), "scale")?;
                if below_minimum(s) {
                    return Err("scale is below the CAD writer minimum".into());
                }
                (s, s)
            };
            let mut reference = acadrust::entities::Insert::new(name, point(at))
                .with_scale(sx, sy, 1.)
                .with_rotation(rotation_deg.rem_euclid(360.).to_radians());
            if reference.x_scale() != sx || reference.y_scale() != sy {
                return Err("scale is below the CAD writer minimum".into());
            }
            super::attributes::attach(doc, &mut reference, attributes)?;
            insert_entity(reference)
        }
        Ellipse {
            center, major_axis: axis, ratio, start_angle_deg, end_angle_deg, start_parameter, end_parameter,
        } => super::curves::ellipse(super::curves::EllipseSpec {
            center, axis, ratio, start_angle_deg, end_angle_deg, start_parameter, end_parameter,
        })?,
        Spline {
            degree, control_points, knots, weights, fit_points, start_tangent, end_tangent, parameterization, closed, periodic,
        } => super::curves::spline(super::curves::SplineSpec {
            degree, control_points, knots, weights, fit_points, start_tangent, end_tangent, parameterization, closed, periodic,
        })?,
        Hatch {
            points, bulges, holes, hole_bulges, edges, hole_edges,
            pattern, pattern_scale, pattern_angle, origin, style, double, pattern_lines, gradient,
        } => {
            let mut hatch = super::curves::hatch(super::curves::HatchSpec {
                points, bulges, holes, hole_bulges, edges, hole_edges,
            })?;
            if let EntityType::Hatch(h) = &mut hatch {
                super::properties::pattern_in(
                    doc,
                    h,
                    super::properties::HatchStyleOpts {
                        name: pattern.as_deref(),
                        scale: pattern_scale,
                        angle: pattern_angle,
                        origin,
                        style: style.as_deref(),
                        double,
                        custom_lines: pattern_lines.as_deref(),
                        gradient: gradient.as_ref(),
                    },
                ).map_err(|e| e.message().to_owned())?;
            }
            hatch
        }
        Mtext {
            at,
            value,
            height,
            width,
            rotation_deg, style, attach, line_spacing,
        } => {
            let content = encode_mtext_content(&value)?;
            // AutoCAD allows rectangle_width == 0.0 to denote unbounded (no-wrap) MText.
            let mut m = acadrust::entities::MText::with_value(content, point(at))
                .with_height(positive(height, "height")?)
                .with_width(non_negative(width, "width")?);
            m.style = resolve_text_style_name(doc, style.as_deref())?;
            m.rotation = rotation_deg.rem_euclid(360.).to_radians();
            MtextLayout { attach, line_spacing }.apply(&mut m).map_err(|e| e.message().to_owned())?;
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
            EntityType::Leader(Box::new(leader))
        }
        Multileader {
            points,
            at,
            value,
            height,
            arrow_size,
        } => {
            // The text is MTEXT content, so it takes the same plain text as `mtext`: a line break
            // is written as `\P`, and `\`, `{`, `}` are escaped, as `set` with `value` does.
            let content = encode_mtext_content(&value)?;
            if !(1..=32).contains(&points.len()) || points.contains(&at) {
                return Err("expected 1..32 tips apart from the text point".into());
            }
            // A line that ends inside the gap on the right does not reach a text on the right.
            let on_left = points.iter().all(|tip| tip[0] - at[0] > height * TEXT_GAP);
            let mut builder = acadrust::entities::MultiLeaderBuilder::new()
                .text(&content, point(at))
                .text_height(positive(height, "height")?)
                .arrowhead_size(positive(arrow_size.unwrap_or(height), "arrow_size")?)
                .landing(false)
                .dogleg_length(0.);
            for tip in points {
                builder = builder.leader_line(vec![point(tip), point(at)])
            }
            let mut ml = builder.build();
            let text_style_handle = resolve_default_text_style_handle(doc);
            ml.style_handle = resolve_default_mleader_style_handle(doc);
            ml.text_style_handle = text_style_handle;
            ml.context.text_style_handle = text_style_handle;
            ml.context.leader_roots[0].connection_point = point(at);
            ml.context.leader_roots[0].landing_distance = 0.;
            text_beside_lines(&mut ml, on_left);
            EntityType::MultiLeader(Box::new(ml))
        }
        table @ Table { .. } => {
            let spec = TableBuildSpec::from_shape(table).ok_or("expected a table")?;
            build_table_entity(doc, spec)?
        }
        shape @ Dimension { .. } => super::dim_modes::entity(doc, shape, &layer, index)
            .map_err(|e| e.message().to_owned())?,
        CenterMark { .. } => return Err("center_mark is added as lines".into()),
    };
    super::properties::apply(
        doc,
        &mut e,
        super::properties::EntityProps {
            lineweight: item.lineweight,
            color: item.color,
            linetype: item.linetype,
            transparency: item.transparency,
            linetype_scale: item.linetype_scale,
        },
    )?;
    e.common_mut().layer = layer;
    if let Some(h) = owner {
        e.common_mut().owner_handle = h;
    }
    if crate::text_decode::entity_has_invalid_coords(&e) {
        return Err("entity coordinates exceed safe bounds (MAX_SAFE_COORD)".into());
    }
    let handle = doc.add_entity(e).map_err(|e| e.to_string())?;
    finalize_added_table(doc, handle).map_err(|e| e.message().to_owned())?;
    Ok(handle)
}

/// A TEXT's own width factor, oblique angle and mirroring (DXF 41 / 51 / 71).
struct TextFormat {
    width_factor: Option<f64>,
    oblique_deg: Option<f64>,
    backward: bool,
    upside_down: bool,
}

impl TextFormat {
    /// Bits of DXF 71 for a text mirrored in X and in Y.
    const BACKWARD: i16 = 2;
    const UPSIDE_DOWN: i16 = 4;

    fn apply(self, t: &mut acadrust::Text) -> Result<(), crate::CadError> {
        use crate::CadError;
        if let Some(w) = self.width_factor {
            if !w.is_finite() || w <= 0. || w > 100. {
                return Err(CadError::invalid_args("text width_factor must be a finite number in (0, 100]"));
            }
            t.width_factor = w;
        }
        if let Some(deg) = self.oblique_deg {
            if !deg.is_finite() || deg.abs() > 85. {
                return Err(CadError::invalid_args("text oblique_deg must be a finite number in [-85, 85]"));
            }
            t.oblique_angle = deg.to_radians();
        }
        let mut flags = t.generation_flags & !(Self::BACKWARD | Self::UPSIDE_DOWN);
        if self.backward {
            flags |= Self::BACKWARD;
        }
        if self.upside_down {
            flags |= Self::UPSIDE_DOWN;
        }
        t.generation_flags = flags;
        Ok(())
    }
}

/// The nine MTEXT attachment points as `d.mtext` names them, in DXF 71 order.
pub(crate) const MTEXT_ATTACH: [&str; 9] = [
    "top_left",
    "top_center",
    "top_right",
    "middle_left",
    "middle_center",
    "middle_right",
    "bottom_left",
    "bottom_center",
    "bottom_right",
];

/// An MTEXT's attachment point and line spacing factor (DXF 71 / 44).
struct MtextLayout {
    attach: Option<String>,
    line_spacing: Option<f64>,
}

impl MtextLayout {
    fn apply(self, m: &mut acadrust::entities::MText) -> Result<(), crate::CadError> {
        use crate::CadError;
        if let Some(name) = self.attach {
            let code = MTEXT_ATTACH
                .iter()
                .position(|a| a.eq_ignore_ascii_case(name.trim()))
                .ok_or_else(|| CadError::invalid_args(format!("mtext attach must be one of {}", MTEXT_ATTACH.join(", "))))?;
            m.attachment_point = acadrust::entities::AttachmentPoint::from(code as i16 + 1);
        }
        if let Some(f) = self.line_spacing {
            if !cad_kernel::is_valid_mtext_line_spacing_factor(f) {
                return Err(CadError::invalid_args("mtext line_spacing must be a finite number in [0.25, 4]"));
            }
            m.line_spacing_factor = f;
        }
        Ok(())
    }
}

#[cfg(test)]
mod name_rule_tests {
    use super::valid_name;
    use crate::writeback::spec_audit::{audit_dxf_spec, ILLEGAL_SYMBOL_CHARS};
    use acadrust::{tables::Layer, CadDocument, DxfVersion};

    #[test]
    fn symbol_names_follow_the_spec_audit_charset_1300() {
        for c in ILLEGAL_SYMBOL_CHARS.chars().chain(['\t', '\n', '\u{7f}']) {
            let name = format!("A{c}B");
            assert!(!valid_name(&name), "{name:?}");
        }
        // Autodesk allows the apostrophe in extended names (review of #1387).
        for name in ["Owner's", "'", "OWNER'S", "云 墙-1", "$PLAN_01", "#1 (B)", "Café-€", "A-WALL 2", "0", "a.b+c~d"] {
            assert!(valid_name(name), "{name}");
        }
        let (long_ascii, long_emoji) = ("x".repeat(256), "😀".repeat(128));
        for name in ["", " A", "A ", long_ascii.as_str(), long_emoji.as_str()] {
            assert!(!valid_name(name), "{name:?}");
        }
        assert!(valid_name(&"x".repeat(255)));
        assert!(valid_name(&"墙".repeat(255)));
    }

    /// `valid_name` and `audit --spec` agree name by name: what the Drawing
    /// accepts the audit passes, and what it refuses the audit flags.
    #[test]
    fn valid_name_agrees_with_the_spec_audit_1300() {
        let names = ["Owner's", "'", "云 墙-1", "a.b+c~d", "A,B", "x`y", "a;b", "a=b", "A<B"];
        for name in names {
            let mut doc = CadDocument::with_version(DxfVersion::AC1032);
            doc.header.extended_names = true;
            let mut layer = Layer::new(name);
            layer.handle = doc.allocate_handle();
            doc.layers.add(layer).expect("add layer");
            let flagged = audit_dxf_spec(&doc)
                .findings
                .iter()
                .any(|f| f.code == "symbol_name_illegal_char");
            assert_eq!(flagged, !valid_name(name), "{name}");
        }
    }
}
