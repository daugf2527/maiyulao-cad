//! Compare logical CAD fields across a DWG/DXF round trip. Storage caches,
//! generated references and DWG-only flags cannot be compared byte-for-byte.
use acadrust::entities::{
    hatch::BoundaryEdge, AcisData, AttributeEntity, EntityCommon, HorizontalAlignment, MText,
    Spline, TextHorizontalAlignment, TextVerticalAlignment, VerticalAlignment,
};
use acadrust::{CadDocument, EntityType, Handle, Vector3};

#[derive(Default)]
pub(super) struct Changes {
    count: usize,
    first: Option<Handle>,
}

impl Changes {
    pub(super) fn record(&mut self, handle: Handle) {
        self.count += 1;
        self.first = Some(self.first.map_or(handle, |h| h.min(handle)));
    }

    pub(super) fn report(self, name: &str, issues: &mut Vec<String>) {
        if let Some(h) = self.first {
            issues.push(format!("{name}({}: first=0x{:X})", self.count, h.value()));
        }
    }
}

pub(crate) fn close(a: f64, b: f64) -> bool {
    a.is_finite()
        && b.is_finite()
        && (a - b).abs() <= 64.0 * f64::EPSILON * a.abs().max(b.abs()).max(1.0)
}

pub(super) fn close_tol(a: f64, b: f64, rel: f64) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= rel * a.abs().max(b.abs()).max(1.0)
}

fn same_angle(a: f64, b: f64) -> bool {
    a.is_finite()
        && b.is_finite()
        && close_tol((a - b).sin(), 0.0, 1e-10)
        && (a - b).cos() > 0.0
}

struct Readback(f64);

impl PartialEq for Readback {
    fn eq(&self, other: &Self) -> bool {
        close(self.0, other.0)
    }
}

pub(crate) fn near(a: Vector3, b: Vector3) -> bool {
    close(a.x, b.x) && close(a.y, b.y) && close(a.z, b.z)
}

fn near2(a: acadrust::Vector2, b: acadrust::Vector2) -> bool {
    close(a.x, b.x) && close(a.y, b.y)
}

fn paired<T>(a: &[T], b: &[T], same: impl Fn(&T, &T) -> bool) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y))
}

/// A writer may materialize a fit-only curve as explicit control points.
/// Matching fit vertices alone cannot establish the shape between them.
pub(crate) fn same_spline_shape(
    before: &Spline,
    after: &Spline,
    place: impl Fn(Vector3) -> Vector3,
) -> bool {
    let Ok(a) = crate::curves::spline_controls(before, place) else { return false };
    let Ok(b) = crate::curves::spline_controls(after, std::convert::identity) else { return false };
    !a.is_empty()
        && crate::curves::spline_closed(before, a.len()) == crate::curves::spline_closed(after, b.len())
        && paired(&a, &b, |x, y| {
            paired(x, y, |p, q| p.iter().zip(q).all(|(&v, &w)| close(v, w)))
        })
}

fn same_hatch(x: &acadrust::entities::Hatch, y: &acadrust::entities::Hatch) -> bool {
    x.is_associative == y.is_associative
        && x.is_solid == y.is_solid
        && x.style == y.style
        && x.is_double == y.is_double
        && x.gradient_color.enabled == y.gradient_color.enabled
        && (!x.gradient_color.enabled
            || (x.gradient_color.name == y.gradient_color.name
                && close(x.gradient_color.angle, y.gradient_color.angle)
                && close(x.gradient_color.shift, y.gradient_color.shift)
                && paired(&x.gradient_color.colors, &y.gradient_color.colors, |u, v| {
                    close(u.value, v.value) && u.color == v.color
                })))
        && near(x.normal, y.normal)
        && close(x.elevation, y.elevation)
        && paired(
            crate::presentation::pattern_lines(x),
            crate::presentation::pattern_lines(y),
            |u, v| {
                crate::presentation::pattern_line(u, |_, n| Readback(n))
                    == crate::presentation::pattern_line(v, |_, n| Readback(n))
            },
        )
        && paired(&x.paths, &y.paths, |u, v| {
            u.flags == v.flags
                && u.boundary_handles == v.boundary_handles
                && paired(&u.edges, &v.edges, same_edge)
        })
}

fn same_edge(a: &BoundaryEdge, b: &BoundaryEdge) -> bool {
    // DXF stores degrees and ASCII decimal coordinates, while the in-memory
    // parameters use binary f64 radians and coordinates.
    match (a, b) {
        (BoundaryEdge::Line(x), BoundaryEdge::Line(y)) => {
            near2(x.start, y.start) && near2(x.end, y.end)
        }
        (BoundaryEdge::CircularArc(x), BoundaryEdge::CircularArc(y)) => {
            near2(x.center, y.center)
                && x.counter_clockwise == y.counter_clockwise
                && close(x.radius, y.radius)
                && close(x.start_angle, y.start_angle)
                && close(x.end_angle, y.end_angle)
        }
        (BoundaryEdge::EllipticArc(x), BoundaryEdge::EllipticArc(y)) => {
            near2(x.center, y.center)
                && x.counter_clockwise == y.counter_clockwise
                && near2(x.major_axis_endpoint, y.major_axis_endpoint)
                && close(x.minor_axis_ratio, y.minor_axis_ratio)
                && close(x.start_angle, y.start_angle)
                && close(x.end_angle, y.end_angle)
        }
        (BoundaryEdge::Polyline(x), BoundaryEdge::Polyline(y)) => {
            x.is_closed == y.is_closed && paired(&x.vertices, &y.vertices, |u, v| near(*u, *v))
        }
        (BoundaryEdge::Spline(x), BoundaryEdge::Spline(y)) => {
            x.degree == y.degree
                && x.rational == y.rational
                && x.periodic == y.periodic
                && paired(&x.knots, &y.knots, |u, v| close(*u, *v))
                && paired(&x.control_points, &y.control_points, |u, v| near(*u, *v))
                && paired(&x.fit_points, &y.fit_points, |u, v| near2(*u, *v))
                && near2(x.start_tangent, y.start_tangent)
                && near2(x.end_tangent, y.end_tangent)
        }
        _ => false,
    }
}

fn same_acis(a: &AcisData, b: &AcisData) -> bool {
    if a.sab_data == b.sab_data && a.sat_data == b.sat_data {
        return true;
    }
    // The DXF writer wraps long SAT records and converts SAB to SAT.
    // Normalize both sides through the same upstream SAT representation.
    fn sat(data: &AcisData) -> Option<acadrust::entities::acis::SatDocument> {
        if data.is_binary {
            let text = data.parse()?.to_sat_string();
            acadrust::entities::acis::SatDocument::parse(&text).ok()
        } else {
            data.parse_sat()
        }
    }
    matches!((sat(a),sat(b)),(Some(x),Some(y)) if !x.records.is_empty() && x == y)
}

pub(crate) fn same_review(a: &EntityType, b: &EntityType) -> bool {
    match (a, b) {
        // Keep the mandatory annotation check focused on placement and
        // message. Styling changes still go through the publication gate.
        (EntityType::Text(x), EntityType::Text(y)) => {
            x.value == y.value
                && near(x.insertion_point, y.insertion_point)
                && close(x.height, y.height)
        }
        (EntityType::Line(_), EntityType::Line(_))
        | (EntityType::Polyline2D(_), EntityType::Polyline2D(_))
        | (EntityType::LwPolyline(_), EntityType::LwPolyline(_)) => same_payload(a, b),
        _ => false,
    }
}

/// Linetype names are case-insensitive: DXF files write `BYBLOCK` or `CONTINUOUS` where a DWG
/// returns the name of the table record. An omitted name is the default `ByLayer`.
pub(super) fn same_linetype(a: &str, b: &str) -> bool {
    fn canonical(s: &str) -> &str {
        if s.eq_ignore_ascii_case("ByLayer") {
            ""
        } else {
            s
        }
    }
    canonical(a).eq_ignore_ascii_case(canonical(b))
}

/// The second alignment point of a text (DXF group 11) has a meaning only when the text is not
/// aligned to the left of its baseline (group 72 or 73 is not 0). DXF files often repeat the
/// insertion point there anyway; a DWG returns the point only where it is used.
fn same_alignment_point(used: bool, a: Option<Vector3>, b: Option<Vector3>) -> bool {
    match (a, b) {
        (Some(p), Some(q)) => near(p, q),
        (None, None) => true,
        _ => !used,
    }
}

/// The same for attributes, which keep an absent point as the origin.
fn same_attribute_alignment(
    horizontal: HorizontalAlignment,
    vertical: VerticalAlignment,
    a: Vector3,
    b: Vector3,
) -> bool {
    let used =
        horizontal != HorizontalAlignment::Left || vertical != VerticalAlignment::Baseline;
    let point = |p: Vector3| (p != Vector3::ZERO).then_some(p);
    same_alignment_point(used, point(a), point(b))
}

pub(crate) fn is_table_roundtrip_xdict(doc: &CadDocument, dict_handle: Handle) -> bool {
    use acadrust::objects::ObjectType;
    let Some(ObjectType::Dictionary(dict)) = doc.objects.get(&dict_handle) else {
        return false;
    };
    if dict.entries.len() != 1 {
        return false;
    }
    let Some(rec_h) = dict.get("ACAD_XREC_ROUNDTRIP") else {
        return false;
    };
    let Some(ObjectType::XRecord(rec)) = doc.objects.get(&rec_h) else {
        return false;
    };
    rec.entries.iter().any(|entry| {
        entry.code == 102 && entry.value.as_string() == Some("ACAD_ROUNDTRIP_2008_TABLE_ENTITY")
    })
}

pub(crate) fn normalize_table_roundtrip_common<'a>(
    actual_doc: &CadDocument,
    expected: &EntityType,
    actual: &'a EntityCommon,
) -> std::borrow::Cow<'a, EntityCommon> {
    if matches!(expected, EntityType::Table(_))
        && expected.common().xdictionary_handle.is_none()
        && actual
            .xdictionary_handle
            .is_some_and(|h| is_table_roundtrip_xdict(actual_doc, h))
    {
        let mut norm = actual.clone();
        norm.xdictionary_handle = None;
        return std::borrow::Cow::Owned(norm);
    }
    std::borrow::Cow::Borrowed(actual)
}

pub(crate) fn same_common(a: &EntityCommon, b: &EntityCommon) -> bool {
    same_owned(a, b, a.owner_handle)
}

pub(crate) fn same_owned(a: &EntityCommon, b: &EntityCommon, owner: Handle) -> bool {
    a.handle == b.handle
        && owner == b.owner_handle
        && a.layer == b.layer
        && a.color == b.color
        && a.color_name == b.color_name
        && a.line_weight == b.line_weight
        && a.invisible == b.invisible
        && a.transparency == b.transparency
        && same_linetype(&a.linetype, &b.linetype)
        && close(a.linetype_scale, b.linetype_scale)
        && a.material_handle == b.material_handle
        && a.xdictionary_handle == b.xdictionary_handle
        && a.reactors == b.reactors
}

fn same_mtext(a: &MText, b: &MText) -> bool {
    // DXF group 90 selects explicit fill or the drawing background.
    const COLOR_FILL: i32 = 1;
    const WINDOW_FILL: i32 = 2;
    let flags = a.background_fill_flags;
    a.is_annotative == b.is_annotative
        && a.column_data == b.column_data
        && a.background_fill_flags == b.background_fill_flags
        && (flags & (COLOR_FILL | WINDOW_FILL) == 0
            || (close(a.background_scale, b.background_scale)
                && a.background_transparency == b.background_transparency
                && (flags & WINDOW_FILL != 0 || a.background_color == b.background_color)))
        && a.value == b.value
        && a.style == b.style
        && a.attachment_point == b.attachment_point
        && near(a.insertion_point, b.insertion_point)
        && near(a.normal, b.normal)
        && close(a.height, b.height)
        // A DWG MTEXT keeps its direction only in the X axis (rotation stays 0),
        // a DXF one may carry only group 50: compare the loaded baseline.
        && same_angle(cad_kernel::mtext_rotation(a), cad_kernel::mtext_rotation(b))
        && close(a.rectangle_width, b.rectangle_width)
}

fn same_embedded(a: Option<&MText>, b: Option<&MText>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => same_mtext(x, y),
        (None, None) => true,
        _ => false,
    }
}

fn same_attribute(a: &AttributeEntity, b: &AttributeEntity) -> bool {
    same_common(&a.common, &b.common)
        && a.tag == b.tag
        && a.value == b.value
        && a.flags == b.flags
        && a.text_style.eq_ignore_ascii_case(&b.text_style)
        && a.text_generation_flags == b.text_generation_flags
        && a.horizontal_alignment == b.horizontal_alignment
        && a.vertical_alignment == b.vertical_alignment
        && close(a.oblique_angle, b.oblique_angle)
        && same_attribute_alignment(
            a.horizontal_alignment,
            a.vertical_alignment,
            a.alignment_point,
            b.alignment_point,
        )
        && near(a.insertion_point, b.insertion_point)
        && near(a.normal, b.normal)
        && close(a.height, b.height)
        && close(a.rotation, b.rotation)
        && close(a.width_factor, b.width_factor)
        && a.is_multiline == b.is_multiline
        && same_embedded(a.embedded_mtext.as_deref(), b.embedded_mtext.as_deref())
}

pub(crate) fn same_attributes(a: &EntityType, b: &EntityType) -> bool {
    if let (Some(x), Some(y)) = (cad_kernel::as_insert(a), cad_kernel::as_insert(b)) {
        // Some DXF producers (including ezdxf) put the layout's handle in
        // inline ATTRIB code 330. The writer uses the containing INSERT.
        // Allow only this one-way normalization within the same sequence.
        return paired(&x.attributes, &y.attributes, |before, after| {
            if before.common.owner_handle != after.common.owner_handle
                && !before.common.handle.is_null()
                && !x.common.owner_handle.is_null()
                && x.common.handle == y.common.handle
                && x.common.owner_handle == y.common.owner_handle
                && before.common.owner_handle == x.common.owner_handle
                && after.common.owner_handle == x.common.handle
                && x.seqend_handle == y.seqend_handle
            {
                let mut normalized = before.clone();
                normalized.common.owner_handle = x.common.handle;
                return same_attribute(&normalized, after);
            }
            same_attribute(before, after)
        });
    }
    match (a, b) {
        (EntityType::AttributeEntity(x), EntityType::AttributeEntity(y)) => same_attribute(x, y),
        (EntityType::AttributeDefinition(x), EntityType::AttributeDefinition(y)) => {
            x.tag == y.tag
                && x.default_value == y.default_value
                && x.prompt == y.prompt
                && x.flags == y.flags
                && x.text_style == y.text_style
                && x.text_generation_flags == y.text_generation_flags
                && x.horizontal_alignment == y.horizontal_alignment
                && x.vertical_alignment == y.vertical_alignment
                && close(x.oblique_angle, y.oblique_angle)
                && same_attribute_alignment(
                    x.horizontal_alignment,
                    x.vertical_alignment,
                    x.alignment_point,
                    y.alignment_point,
                )
                && near(x.insertion_point, y.insertion_point)
                && near(x.normal, y.normal)
                && close(x.height, y.height)
                && close(x.rotation, y.rotation)
                && close(x.width_factor, y.width_factor)
                && x.is_multiline == y.is_multiline
                && same_embedded(x.embedded_mtext.as_deref(), y.embedded_mtext.as_deref())
        }
        _ => true,
    }
}

fn same_viewport_layers(a: &[Handle], b: &[Handle]) -> bool {
    if a == b {
        return true;
    }
    if a.len() != b.len() {
        return false;
    }
    // The frozen layer list has no display order. Preserve multiplicity.
    let mut left = a.to_vec();
    let mut right = b.to_vec();
    left.sort_unstable();
    right.sort_unstable();
    left == right
}

/// DWG readers derive viewport IDs from the layout order. Splitting can
/// legitimately renumber a retained view without changing its projection.
pub(crate) fn same_viewport_projection(
    x: &acadrust::entities::Viewport,
    y: &acadrust::entities::Viewport,
) -> bool {
    let pt = |p: Vector3, q: Vector3| {
        close_tol(p.x, q.x, 1e-10) && close_tol(p.y, q.y, 1e-10)
    };
    x.is_locked() == y.is_locked()
        && same_angle(x.twist_angle, y.twist_angle)
        && near(x.view_direction, y.view_direction)
        && near(x.view_target, y.view_target)
        && same_viewport_layers(&x.frozen_layers, &y.frozen_layers)
        && pt(x.center, y.center)
        && close_tol(x.width, y.width, 1e-10)
        && close_tol(x.height, y.height, 1e-10)
        && pt(x.view_center, y.view_center)
        && close_tol(x.view_height, y.view_height, 1e-10)
}

/// The caller also checks identity and common fields for *all* entity types.
/// Keep this comparison independent of visibility, projection and tessellation.
pub(super) fn same_payload(a: &EntityType, b: &EntityType) -> bool {
    if crate::presentation::read(a, |_, v| Readback(v))
        != crate::presentation::read(b, |_, v| Readback(v))
    {
        return false;
    }
    if let (Some(x), Some(y)) = (cad_kernel::as_insert(a), cad_kernel::as_insert(b)) {
        return x.block_name == y.block_name
            && near(x.insert_point, y.insert_point)
            && near(x.normal, y.normal)
            && close(x.rotation, y.rotation)
            && close(x.x_scale(), y.x_scale())
            && close(x.y_scale(), y.y_scale())
            && close(x.z_scale(), y.z_scale())
            && x.column_count == y.column_count
            && x.row_count == y.row_count
            && close(x.row_spacing, y.row_spacing)
            && close(x.column_spacing, y.column_spacing);
    }
    match (a, b) {
        (EntityType::Line(x), EntityType::Line(y)) => {
            near(x.start, y.start)
                && near(x.end, y.end)
                && near(x.normal, y.normal)
                && close(x.thickness, y.thickness)
        }
        (EntityType::Point(x), EntityType::Point(y)) => {
            near(x.location, y.location)
                && near(x.normal, y.normal)
                && close(x.thickness, y.thickness)
        }
        (EntityType::Circle(x), EntityType::Circle(y)) => {
            near(x.center, y.center)
                && near(x.normal, y.normal)
                && close(x.radius, y.radius)
                && close(x.thickness, y.thickness)
        }
        (EntityType::Arc(x), EntityType::Arc(y)) => {
            near(x.center, y.center)
                && near(x.normal, y.normal)
                && close(x.radius, y.radius)
                && close(x.thickness, y.thickness)
                && close(x.start_angle, y.start_angle)
                && close(x.end_angle, y.end_angle)
        }
        (EntityType::Ellipse(x), EntityType::Ellipse(y)) => {
            near(x.center, y.center)
                && near(x.normal, y.normal)
                && near(x.major_axis, y.major_axis)
                && close(x.minor_axis_ratio, y.minor_axis_ratio)
                && close(x.start_parameter, y.start_parameter)
                && close(x.end_parameter, y.end_parameter)
        }
        (EntityType::Ray(x), EntityType::Ray(y)) => {
            near(x.base_point, y.base_point) && near(x.direction, y.direction)
        }
        (EntityType::XLine(x), EntityType::XLine(y)) => {
            near(x.base_point, y.base_point) && near(x.direction, y.direction)
        }
        (EntityType::LwPolyline(x), EntityType::LwPolyline(y)) => {
            x.is_closed == y.is_closed
                && x.plinegen == y.plinegen
                && near(x.normal, y.normal)
                && close(x.elevation, y.elevation)
                && close(x.thickness, y.thickness)
                && close(x.constant_width, y.constant_width)
                && paired(&x.vertices, &y.vertices, |u, v| {
                    close(u.location.x, v.location.x)
                        && close(u.location.y, v.location.y)
                        && close(u.bulge, v.bulge)
                        && close(u.start_width, v.start_width)
                        && close(u.end_width, v.end_width)
                })
        }
        (EntityType::Polyline2D(x), EntityType::Polyline2D(y)) => {
            x.flags == y.flags
                && x.seqend_line_weight == y.seqend_line_weight
                && near(x.normal, y.normal)
                && close(x.elevation, y.elevation)
                && close(x.thickness, y.thickness)
                && close(x.start_width, y.start_width)
                && close(x.end_width, y.end_width)
                && paired(&x.vertices, &y.vertices, |u, v| {
                    near(u.location, v.location)
                        && u.line_weight == v.line_weight
                        && close(u.bulge, v.bulge)
                        && close(u.start_width, v.start_width)
                        && close(u.end_width, v.end_width)
                        && u.flags == v.flags
                })
        }
        (EntityType::Polyline(x), EntityType::Polyline(y)) => {
            x.flags == y.flags
                && paired(&x.vertices, &y.vertices, |u, v| {
                    near(u.location, v.location) && u.flags == v.flags
                })
        }
        (EntityType::Polyline3D(x), EntityType::Polyline3D(y)) => {
            x.flags == y.flags
                && near(x.normal, y.normal)
                && close(x.elevation, y.elevation)
                && paired(&x.vertices, &y.vertices, |u, v| {
                    near(u.position, v.position) && u.flags == v.flags
                })
        }
        (EntityType::Text(x), EntityType::Text(y)) => {
            let aligned = x.horizontal_alignment != TextHorizontalAlignment::Left
                || x.vertical_alignment != TextVerticalAlignment::Baseline;
            same_review(a, b)
                && x.horizontal_alignment == y.horizontal_alignment
                && x.vertical_alignment == y.vertical_alignment
                && same_alignment_point(aligned, x.alignment_point, y.alignment_point)
                && close(x.thickness, y.thickness)
                && near(x.normal, y.normal)
                && same_angle(x.rotation, y.rotation)
        }
        (EntityType::MText(x), EntityType::MText(y)) => same_mtext(x, y),
        (EntityType::Body(x), EntityType::Body(y)) => same_acis(&x.acis_data, &y.acis_data),
        (EntityType::Region(x), EntityType::Region(y)) => same_acis(&x.acis_data, &y.acis_data),
        (EntityType::Solid3D(x), EntityType::Solid3D(y)) => same_acis(&x.acis_data, &y.acis_data),
        (EntityType::Surface(x), EntityType::Surface(y)) => same_acis(&x.acis_data, &y.acis_data),
        (EntityType::Dimension(x), EntityType::Dimension(y)) => {
            std::mem::discriminant(x.as_ref()) == std::mem::discriminant(y.as_ref())
                && x.base().block_name == y.base().block_name
                && crate::presentation::dimension_geometry(x, Readback)
                    == crate::presentation::dimension_geometry(y, Readback)
                && near(x.base().normal, y.base().normal)
                && near(x.base().insertion_point, y.base().insertion_point)
                && near(x.base().insertion_scale, y.base().insertion_scale)
                && near(x.definition_point(), y.definition_point())
                && close(x.measurement(), y.measurement())
                && x.base().text == y.base().text
                && near(x.base().text_middle_point, y.base().text_middle_point)
        }
        (EntityType::Face3D(x), EntityType::Face3D(y)) => {
            near(x.first_corner, y.first_corner)
                && near(x.second_corner, y.second_corner)
                && near(x.third_corner, y.third_corner)
                && near(x.fourth_corner, y.fourth_corner)
                && x.invisible_edges == y.invisible_edges
        }
        (EntityType::Solid(x), EntityType::Solid(y)) => {
            near(x.first_corner, y.first_corner)
                && near(x.second_corner, y.second_corner)
                && near(x.third_corner, y.third_corner)
                && near(x.fourth_corner, y.fourth_corner)
                && near(x.normal, y.normal)
                && close(x.thickness, y.thickness)
                && x.is_trace == y.is_trace
        }
        (EntityType::Mesh(x), EntityType::Mesh(y)) => {
            x.faces == y.faces
                && x.edges == y.edges
                && x.subdivision_level == y.subdivision_level
                && paired(&x.vertices, &y.vertices, |u, v| near(*u, *v))
        }
        (EntityType::PolyfaceMesh(x), EntityType::PolyfaceMesh(y)) => {
            paired(&x.vertices, &y.vertices, |u, v| {
                near(u.location, v.location)
            }) && paired(&x.faces, &y.faces, |u, v| {
                (u.index1, u.index2, u.index3, u.index4) == (v.index1, v.index2, v.index3, v.index4)
            })
        }
        (EntityType::PolygonMesh(x), EntityType::PolygonMesh(y)) => {
            x.m_vertex_count == y.m_vertex_count
                && x.n_vertex_count == y.n_vertex_count
                && x.flags == y.flags
                && paired(&x.vertices, &y.vertices, |u, v| {
                    near(u.location, v.location)
                })
        }
        (EntityType::Leader(x), EntityType::Leader(y)) => {
            x.arrow_enabled==y.arrow_enabled && x.dimension_style==y.dimension_style && x.annotation_handle==y.annotation_handle && x.path_type==y.path_type && x.creation_type==y.creation_type &&
            near(x.normal, y.normal) && paired(&x.vertices, &y.vertices, |u, v| near(*u, *v))
        }
        (EntityType::MultiLeader(x), EntityType::MultiLeader(y)) => {
            let (a, b) = (&x.context, &y.context);
            x.content_type == y.content_type
                && x.text() == y.text()
                && near(a.text_location, b.text_location)
                && close(a.text_height, b.text_height)
                && close(a.arrowhead_size, b.arrowhead_size)
                && paired(&a.leader_roots, &b.leader_roots, |u, v| {
                    near(u.connection_point, v.connection_point)
                        && paired(&u.lines, &v.lines, |l, r| {
                            paired(&l.points, &r.points, |p, q| near(*p, *q))
                        })
                })
        }
        (EntityType::Table(x), EntityType::Table(y)) => {
            near(x.insertion_point, y.insertion_point)
                && near(x.horizontal_direction, y.horizontal_direction)
                && x.row_count() == y.row_count()
                && x.column_count() == y.column_count()
                && paired(&x.rows, &y.rows, |a, b| close(a.height, b.height))
                && paired(&x.columns, &y.columns, |a, b| close(a.width, b.width))
                && (0..x.row_count())
                    .all(|i| (0..x.column_count()).all(|j| x.cell_text(i, j) == y.cell_text(i, j)))
        }
        (EntityType::Hatch(x), EntityType::Hatch(y)) => same_hatch(x, y),
        (EntityType::Spline(x), EntityType::Spline(y)) => {
            x.degree == y.degree
                && x.flags.closed == y.flags.closed
                && x.flags.periodic == y.flags.periodic
                && x.fit_points == y.fit_points
                && x.weights == y.weights
                && (x.fit_points.is_empty()
                    || near(x.begin_tangent, y.begin_tangent) && near(x.end_tangent, y.end_tangent))
                && if x.control_points.is_empty() && !x.fit_points.is_empty() {
                    same_spline_shape(x, y, std::convert::identity)
                } else {
                    x.control_points == y.control_points && x.knots == y.knots
                }
        }
        (EntityType::Wipeout(x), EntityType::Wipeout(y)) => {
            let pt = |p: Vector3, q: Vector3| {
                close_tol(p.x, q.x, 1e-10) && close_tol(p.y, q.y, 1e-10)
            };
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
        (EntityType::Viewport(x), EntityType::Viewport(y)) => {
            x.id == y.id && same_viewport_projection(x, y)
        }
        _ => std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

/// AutoCAD may reassign the numeric suffix of a flagged anonymous block.
/// Matching only a prefix would also admit named records and layout blocks.
pub(crate) fn same_block_identity(
    before: &CadDocument,
    after: &CadDocument,
    a: &acadrust::tables::BlockRecord,
    b: &acadrust::tables::BlockRecord,
) -> bool {
    fn family(name: &str) -> Option<u8> {
        match name.as_bytes() {
            [b'*', kind, digits @ ..] if kind.is_ascii_alphabetic()
                && !digits.is_empty() && digits.iter().all(u8::is_ascii_digit) => Some(*kind),
            _ => None,
        }
    }
    if a.handle != b.handle || a.flags.anonymous != b.flags.anonymous {
        return false;
    }
    // R14 drawings call the layout blocks `*MODEL_SPACE`, DXF files call them `*Model_Space`.
    if a.name.eq_ignore_ascii_case(&b.name) {
        return true;
    }
    a.flags.anonymous && !a.handle.is_null()
        && family(&a.name).is_some_and(|k| family(&b.name) == Some(k))
        && a.entity_handles == b.entity_handles
        && near(a.base_point, b.base_point)
        && before.dynamic_block_definition(a.handle) == after.dynamic_block_definition(b.handle)
}

pub(super) fn same_insert(
    expected: &CadDocument, actual: &CadDocument, a: &EntityType, b: &EntityType,
) -> bool {
    let (Some(x), Some(y)) = (cad_kernel::as_insert(a), cad_kernel::as_insert(b)) else { return false };
    if x.block_name == y.block_name {
        return same_payload(a, b);
    }
    let Some((left, right)) = expected.block_records.get(&x.block_name)
        .zip(actual.block_records.get(&y.block_name)) else { return false };
    if !same_block_identity(expected, actual, left, right)
        || expected.dynamic_definition_for_insert(x.common.handle)
            != actual.dynamic_definition_for_insert(y.common.handle)
        || x.view_rep_handle != y.view_rep_handle
    {
        return false;
    }
    let mut normalized = a.clone();
    let Some(insert) = cad_kernel::expander::as_insert_mut(&mut normalized) else { return false };
    insert.block_name.clone_from(&y.block_name);
    same_payload(&normalized, b)
}

/// Compare entity geometry and attributes across documents, allowing DWG writers to
/// renumber anonymous `*D` dimension display blocks as long as their persistent block
/// record handle matches.
pub(crate) fn same_entity_geometry(
    expected: &CadDocument,
    actual: &CadDocument,
    a: &EntityType,
    b: &EntityType,
) -> bool {
    if !same_attributes(a, b) {
        return false;
    }
    if cad_kernel::as_insert(a).is_some() {
        return same_insert(expected, actual, a, b);
    }
    if let (EntityType::Dimension(x), EntityType::Dimension(y)) = (a, b) {
        let same_block_handle = if x.base().block_name.is_empty() && y.base().block_name.is_empty() {
            true
        } else {
            expected
                .block_records
                .get(&x.base().block_name)
                .zip(actual.block_records.get(&y.base().block_name))
                .is_some_and(|(br_a, br_b)| br_a.handle == br_b.handle)
        };
        if !same_block_handle {
            return false;
        }
        if x.base().style_name != y.base().style_name {
            return false;
        }
        if x.base().block_name != y.base().block_name {
            let mut normalized = x.clone();
            normalized.base_mut().block_name = y.base().block_name.clone();
            return same_payload(&EntityType::Dimension(normalized), b);
        }
    }
    same_payload(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::writeback::{
        enforce_writeback_publication_gate, publish_annotation, writeback_differences,
    };
    use acadrust::entities::{Dimension, DimensionLinear, Hatch, Insert, Solid3D, Text};
    use acadrust::{CadDocument, Color, DxfWriter, Line};
    use std::fs;

    fn baseline() -> (CadDocument, Handle) {
        let mut doc = CadDocument::new();
        let h = doc
            .add_entity(EntityType::Line(Line::from_coords(0., 1., 2., 3., 4., 5.)))
            .unwrap();
        (doc, h)
    }

    #[test]
    fn viewport_checks_camera_and_frozen_layers_independently_of_the_frame() {
        let mut view = acadrust::entities::Viewport::new();
        view.frozen_layers = vec![Handle::new(7), Handle::new(8)];
        let entity = |v| EntityType::Viewport(Box::new(v));
        let before = entity(view.clone());
        view.frozen_layers.reverse();
        view.twist_angle = std::f64::consts::TAU;
        assert!(same_payload(&before, &entity(view.clone())));
        view.twist_angle = std::f64::consts::FRAC_PI_2;
        assert!(!same_payload(&before, &entity(view.clone())));
        view.twist_angle = 0.0;
        view.view_target = Vector3::UNIT_Z;
        assert!(!same_payload(&before, &entity(view.clone())));
        view.view_target = Vector3::ZERO;
        view.view_direction = Vector3::UNIT_X;
        assert!(!same_payload(&before, &entity(view.clone())));
        view.view_direction = Vector3::UNIT_Z;
        view.frozen_layers[0] = Handle::new(9);
        assert!(!same_payload(&before, &entity(view)));
    }

    #[test]
    fn line_pattern_continuity_is_part_of_a_lightweight_polyline() {
        let mut line = acadrust::entities::LwPolyline::from_points(vec![
            acadrust::Vector2::new(0., 0.),
            acadrust::Vector2::new(1., 0.),
            acadrust::Vector2::new(1., 1.),
        ]);
        let before = EntityType::LwPolyline(line.clone());
        assert!(same_payload(&before, &before));
        line.plinegen = !line.plinegen;
        assert!(!same_payload(&before, &EntityType::LwPolyline(line)));
    }

    #[test]
    fn mtext_rejects_annotation_and_column_drift_independently() {
        let mut text = MText::new();
        text.background_fill_flags = 2;
        text.column_data.column_type = 2;
        text.column_data.column_count = 1;
        text.column_data.width = 40.0;
        text.column_data.heights = vec![30.0];
        let original = EntityType::MText(Box::new(text.clone()));
        let matches = |t| same_payload(&original, &EntityType::MText(Box::new(t)));
        assert!(matches(text.clone()));
        let mut annotated = text.clone();
        annotated.is_annotative = !text.is_annotative;
        assert!(!matches(annotated));
        let mut resized = text.clone();
        resized.column_data.heights[0] = 20.0;
        assert!(!matches(resized));
        text.column_data = MText::new().column_data;
        assert!(!matches(text));
    }

    #[test]
    fn mtext_compares_the_loaded_baseline_not_the_raw_angle() {
        use std::f64::consts::{FRAC_PI_2, TAU};
        let text = |rotation: f64, axis: Option<Vector3>| {
            let mut t = MText::new();
            t.rotation = rotation;
            t.dwg_x_direction = axis;
            EntityType::MText(Box::new(t))
        };
        let up = Some(Vector3::new(0., 1., 0.));
        // DWG round trip: both sides load rotation 0, only the axis moved.
        assert!(!same_payload(&text(0., up), &text(0., Some(Vector3::UNIT_X))));
        assert!(!same_payload(&text(0., up), &text(0., Some(Vector3::new(0., -1., 0.)))));
        assert!(!same_payload(&text(0., up), &text(0., None)));
        // DWG against DXF: the same baseline as an axis or as group 50.
        assert!(same_payload(&text(0., up), &text(FRAC_PI_2, None)));
        assert!(!same_payload(&text(0., up), &text(0.1 + FRAC_PI_2, None)));
        // The axis length and a stale angle beside it carry no direction.
        assert!(same_payload(&text(0., up), &text(0., Some(Vector3::new(0., 7., 0.)))));
        assert!(same_payload(&text(1., up), &text(0., up)));
        // A zero axis falls back to the angle, which still wraps by a full turn.
        assert!(same_payload(&text(0., Some(Vector3::ZERO)), &text(TAU, None)));
        assert!(same_payload(&text(0., Some(Vector3::new(1., -1e-17, 0.))), &text(0., None)));
    }

    #[test]
    fn mtext_checks_active_mask_properties_and_frame_visibility() {
        let mut text = MText::new();
        let entity = |t| EntityType::MText(Box::new(t));
        let plain = entity(text.clone());
        text.background_color = Color::Index(2);
        assert!(same_payload(&plain, &entity(text.clone())));
        text.background_fill_flags = 1;
        let masked = entity(text.clone());
        assert!(!same_payload(&plain, &masked));
        text.background_color = Color::Index(3);
        assert!(!same_payload(&masked, &entity(text.clone())));
        text.background_color = Color::Index(2);
        text.background_scale += 1.;
        assert!(!same_payload(&masked, &entity(text.clone())));
        text.background_scale -= 1.;
        text.background_transparency = 1;
        assert!(!same_payload(&masked, &entity(text.clone())));
        text.background_fill_flags = 3;
        let window = entity(text.clone());
        text.background_color = Color::Index(5);
        assert!(same_payload(&window, &entity(text.clone())));
        text.background_fill_flags = 16;
        assert!(!same_payload(&plain, &entity(text)));
    }

    #[test]
    fn unchanged_geometry_does_not_hide_presentation_loss() {
        let mut text = Text::new();
        let original = EntityType::Text(text.clone());
        text.generation_flags = 2;
        assert!(!same_payload(&original, &EntityType::Text(text)));

        let mut mtext = MText::new();
        let original = EntityType::MText(Box::new(mtext.clone()));
        mtext.line_spacing_factor = 1.5;
        assert!(!same_payload(&original, &EntityType::MText(Box::new(mtext))));

        let mut dim = DimensionLinear::new(Vector3::ZERO, Vector3::UNIT_X);
        let original = EntityType::Dimension(Box::new(Dimension::Linear(dim.clone())));
        dim.base.text_rotation = 0.2;
        assert!(!same_payload(&original, &EntityType::Dimension(Box::new(Dimension::Linear(dim)))));

        let mut hatch = Hatch::new();
        let original = EntityType::Hatch(Box::new(hatch.clone()));
        hatch.pattern_angle = 0.001;
        assert!(!same_payload(&original, &EntityType::Hatch(Box::new(hatch))));
    }

    #[test]
    fn matching_fit_points_do_not_hide_a_changed_control_net() {
        let fit = Spline::from_fit_points(vec![
            Vector3::ZERO, Vector3::new(2., 3., 0.), Vector3::new(4., 0., 0.),
        ]);
        let mut changed = Spline::from_control_points(3, vec![
            Vector3::ZERO, Vector3::new(1., -3., 0.), Vector3::new(3., -3., 0.),
            Vector3::new(4., 0., 0.),
        ]);
        changed.fit_points.clone_from(&fit.fit_points);
        let original = EntityType::Spline(fit);
        assert!(same_payload(&original, &original));
        assert!(!same_payload(&original, &EntityType::Spline(changed)));
    }

    fn check(doc: &CadDocument, actual: &CadDocument, name: &str) {
        let diff = writeback_differences(doc, actual);
        assert!(diff.iter().any(|s| s.starts_with(name)), "{diff:?}");
    }

    #[test]
    fn unchanged_measurement_does_not_hide_shifted_dimension_witnesses() {
        let mut dim = DimensionLinear::new(Vector3::ZERO, Vector3::UNIT_X);
        let original = EntityType::Dimension(Box::new(Dimension::Linear(dim.clone())));
        dim.first_point.y += 2.;
        dim.second_point.y += 2.;
        let moved = EntityType::Dimension(Box::new(Dimension::Linear(dim)));
        assert!(!same_payload(&original, &moved));
    }

    #[test]
    fn readback_detects_same_handle_metadata_damage() {
        use acadrust::objects::{ObjectType, XRecord};
        let (mut doc, h) = baseline();
        let mut record = XRecord::new();
        let id = doc.allocate_handle();
        record.handle = id;
        record.add_handle(340, h);
        record.add_string(1, "A");
        doc.objects.insert(id, ObjectType::XRecord(record));
        let mut saved = doc.clone();
        if let Some(ObjectType::XRecord(r)) = saved.objects.get_mut(&id) {
            r.entries.pop();
            r.add_string(1, "B");
        }
        check(&doc, &saved, "object_content(");
        let mut saved = doc.clone();
        saved.text_styles.get_mut("Standard").unwrap().width_factor = 0.71;
        check(&doc, &saved, "text_style_content(");
        let mut saved = doc.clone();
        saved.block_records.get_mut("*Model_Space").unwrap().scale_uniformly = true;
        check(&doc, &saved, "block_content(");
    }

    #[test]
    fn writeback_detects_equal_count_replacements_and_changed_owners() {
        let (doc, h) = baseline();
        let mut saved = doc.clone();
        let line = saved.remove_entity(h).unwrap();
        saved
            .add_entity(EntityType::Line(Line::from_coords(0., 1., 2., 3., 4., 5.)))
            .unwrap();
        assert_eq!(doc.entity_count(), saved.entity_count());
        check(&doc, &saved, "missing_entities(");
        check(&doc, &saved, "unexpected_entities(");
        check(&doc, &saved, "block_content(");
        let mut saved = doc.clone();
        saved.get_entity_mut(h).unwrap().common_mut().owner_handle = line.common().handle;
        check(&doc, &saved, "entity_properties(");
        let mut saved = doc.clone();
        saved.get_entity_mut(h).unwrap().common_mut().color = Color::RED;
        check(&doc, &saved, "entity_properties(");
    }

    #[test]
    fn inline_attribute_normalization_does_not_allow_reparenting() {
        let mut ins = Insert::new("Door", Vector3::ZERO);
        ins.common.handle = Handle::new(20);
        ins.common.owner_handle = Handle::new(10);
        ins.seqend_handle = Some(Handle::new(22));
        let mut attr = AttributeEntity::new("NUMBER".into(), "D1".into());
        attr.common.handle = Handle::new(21);
        attr.common.owner_handle = ins.common.owner_handle;
        ins.attributes.push(attr);
        let source = EntityType::Insert(ins.clone());
        ins.attributes[0].common.owner_handle = ins.common.handle;
        let normalized = EntityType::Insert(ins.clone());
        assert!(same_attributes(&source, &normalized));
        assert!(!same_attributes(&normalized, &source));
        ins.attributes[0].common.owner_handle = Handle::new(23);
        assert!(!same_attributes(&source, &EntityType::Insert(ins)));
    }

    #[test]
    fn writeback_detects_array_and_inline_attribute_damage_without_xdata() {
        let (mut doc, _) = baseline();
        let mut ins = Insert::new("B", Vector3::ZERO);
        ins.row_count = 2;
        ins.row_spacing = 2.;
        let mut attr = AttributeEntity::new("ID".into(), "ORIGINAL".into());
        attr.common.handle = doc.allocate_handle();
        ins.attributes.push(attr);
        let h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        let mut saved = doc.clone();
        let EntityType::Insert(x) = saved.get_entity_mut(h).unwrap() else {
            panic!()
        };
        x.row_count = 1;
        x.attributes[0].value = "CHANGED".into();
        check(&doc, &saved, "entity_attributes(");
        check(&doc, &saved, "entity_geometry(");
        let EntityType::Insert(x) = saved.get_entity_mut(h).unwrap() else {
            panic!()
        };
        x.attributes.clear();
        check(&doc, &saved, "entity_attributes(");
    }

    #[test]
    fn writeback_rejects_missing_acis_payload_and_nonfinite_coordinates() {
        let (mut doc, h) = baseline();
        let mut solid = Solid3D::new();
        solid.set_sat_document(&acadrust::entities::acis::primitives::build_box(
            [0.; 3], 1., 2., 3.,
        ));
        let solid_h = doc.add_entity(EntityType::Solid3D(solid)).unwrap();
        let mut saved = doc.clone();
        assert!(writeback_differences(&doc, &saved).is_empty());
        let EntityType::Solid3D(s) = saved.get_entity_mut(solid_h).unwrap() else {
            panic!()
        };
        s.acis_data = AcisData::new();
        check(&doc, &saved, "entity_geometry(1:");
        let EntityType::Line(line) = saved.get_entity_mut(h).unwrap() else {
            panic!()
        };
        line.start.z = f64::INFINITY;
        check(&doc, &saved, "entity_geometry(2:");
    }

    #[test]
    fn writeback_changed_z_refuses_publication_and_cleans_staging_file() {
        let (doc, h) = baseline();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.dxf");
        let target = temp.path().join("target.dxf");
        DxfWriter::new(&doc).write_to_file(&source).unwrap();
        fs::write(&target, b"existing").unwrap();
        let mut damaged = doc.clone();
        let EntityType::Line(line) = damaged.get_entity_mut(h).unwrap() else {
            panic!()
        };
        line.end.z += 1.;
        let err = publish_annotation(
            &source,
            crate::cache_version::FileVersion::read(&source, None).unwrap(),
            &target,
            false,
            |writer| {
                DxfWriter::new(&damaged)
                    .write_to_writer(writer)
                    .map_err(|e| e.to_string())
            },
            |reread| {
                enforce_writeback_publication_gate(
                    &target,
                    true,
                    false,
                    false,
                    &[],
                    &writeback_differences(&doc, reread),
                )
            },
        )
        .unwrap_err();
        assert!(
            err.starts_with("LOSSY_WRITE_REFUSED:") && err.contains("entity_geometry(1:"),
            "{err}"
        );
        assert_eq!(fs::read(target).unwrap(), b"existing");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
    }

    #[test]
    fn explicit_bylayer_linetype_matches_omitted_default_without_hiding_real_changes() {
        let mut a = EntityCommon::new();
        let mut b = EntityCommon::new();
        a.linetype = "ByLayer".into();
        assert!(same_common(&a, &b));
        b.linetype = "ByBlock".into();
        assert!(!same_common(&a, &b));
        b.linetype = "Continuous".into();
        assert!(!same_common(&a, &b));
    }

    #[test]
    fn linetype_names_are_compared_without_letter_case() {
        for (a, b) in [("BYBLOCK", "ByBlock"), ("CONTINUOUS", "Continuous"), ("BYLAYER", "")] {
            assert!(same_linetype(a, b) && same_linetype(b, a), "{a} {b}");
        }
        for (a, b) in [("BYBLOCK", "BYLAYER"), ("CONTINUOUS", ""), ("DASHED", "DASHED2")] {
            assert!(!same_linetype(a, b) && !same_linetype(b, a), "{a} {b}");
        }
        let (mut doc, _) = baseline();
        let mut layer = acadrust::tables::Layer::new("WALL");
        layer.line_type = "CONTINUOUS".into();
        doc.layers.add(layer).unwrap();
        let mut actual = doc.clone();
        actual.layers.get_mut("WALL").unwrap().line_type = "Continuous".into();
        assert_eq!(writeback_differences(&doc, &actual), Vec::<String>::new());
        actual.layers.get_mut("WALL").unwrap().line_type = "DASHED".into();
        assert_eq!(writeback_differences(&doc, &actual), ["layer_props(1)"]);
    }

    /// Only a text that is not aligned to the left of its baseline uses the second alignment point.
    #[test]
    fn an_alignment_point_may_be_lost_only_where_it_is_unused() {
        let (p, q) = (Vector3::new(5., 50., 0.), Vector3::new(5., 51., 0.));
        let text = |horizontal, vertical, point| {
            let mut t = Text::with_value("A", p);
            t.horizontal_alignment = horizontal;
            t.vertical_alignment = vertical;
            t.alignment_point = point;
            EntityType::Text(t)
        };
        let (left, right) = (TextHorizontalAlignment::Left, TextHorizontalAlignment::Right);
        let (baseline, top) = (TextVerticalAlignment::Baseline, TextVerticalAlignment::Top);
        for (h, v, used) in [(left, baseline, false), (right, baseline, true), (left, top, true)] {
            let (with, without) = (text(h, v, Some(p)), text(h, v, None));
            assert_eq!(same_payload(&with, &without), !used, "{h:?} {v:?}");
            assert_eq!(same_payload(&without, &with), !used, "{h:?} {v:?}");
            assert!(!same_payload(&with, &text(h, v, Some(q))), "{h:?} {v:?}");
        }

        let attribute = |horizontal, vertical, point| {
            let mut a = AttributeEntity::new("TAG".into(), "1".into());
            a.horizontal_alignment = horizontal;
            a.vertical_alignment = vertical;
            a.alignment_point = point;
            a
        };
        let (left, right) = (HorizontalAlignment::Left, HorizontalAlignment::Right);
        let (baseline, top) = (VerticalAlignment::Baseline, VerticalAlignment::Top);
        for (h, v, used) in [(left, baseline, false), (right, baseline, true), (left, top, true)] {
            let (with, without) = (attribute(h, v, p), attribute(h, v, Vector3::ZERO));
            assert_eq!(same_attribute(&with, &without), !used, "{h:?} {v:?}");
            assert_eq!(same_attribute(&without, &with), !used, "{h:?} {v:?}");
            assert!(!same_attribute(&with, &attribute(h, v, q)), "{h:?} {v:?}");
        }
    }
}
