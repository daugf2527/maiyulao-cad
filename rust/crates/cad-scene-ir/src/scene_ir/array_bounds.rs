//! Bound a whole nested definition once, without creating any placed rows.
//! Instance queries prune only outer grids to keep each public bbox complete.
use super::{BuildCtx, CadDocument, EntityType, Insert, Mat4};
use crate::decode_ctx::{DocDecodeCtx, HostTextSyntax};
use acadrust::entities::BoundaryEdge;
use acadrust::tables::BlockRecord;
use acadrust::Vector3;

pub(super) fn independent(doc: &CadDocument) -> bool {
    // Masks and synthetic number tokens depend on other rows in the scene
    // (including the drawing-wide median glyph height).
    !doc.entities().any(|e| match e {
        EntityType::Wipeout(_) => true,
        EntityType::Text(t) => {
            crate::is_single_numeric_token_char(t.value.trim())
                || t.common.xdictionary_handle.is_some()
        }
        EntityType::MText(t) => {
            crate::is_single_numeric_token_char(crate::strip_mtext_formatting(&t.value).trim())
                || t.common.xdictionary_handle.is_some()
        }
        EntityType::AttributeDefinition(t) => t.flags.constant,
        EntityType::AttributeEntity(t) => {
            HostTextSyntax::of_attrib(t) == HostTextSyntax::MText
                || crate::is_single_numeric_token_char(t.value.trim())
        }
        _ => cad_kernel::as_insert(e).is_some_and(|i| {
            i.attributes.iter().any(|a| {
                HostTextSyntax::of_attrib(a) == HostTextSyntax::MText
                    || a.common.xdictionary_handle.is_some()
                    || crate::is_single_numeric_token_char(a.value.trim())
            })
        }),
    })
}

struct Envelope {
    lo: [f64; 2],
    hi: [f64; 2],
    magnitude: f64,
}

impl Envelope {
    fn new() -> Self {
        Self {
            lo: [f64::INFINITY; 2],
            hi: [f64::NEG_INFINITY; 2],
            magnitude: 1.,
        }
    }

    fn add(&mut self, x: f64, y: f64) -> Option<()> {
        for (i, v) in [x, y].into_iter().enumerate() {
            if !crate::coord_is_valid(v) {
                return None;
            }
            self.lo[i] = self.lo[i].min(v);
            self.hi[i] = self.hi[i].max(v);
            self.magnitude = self.magnitude.max(v.abs());
        }
        Some(())
    }

    fn corners(&self) -> [Vector3; 4] {
        // The scene composes matrices before applying vertices, whereas
        // envelopes are propagated from the leaves. Round outwards at
        // every level, retaining the scale before translation cancellation.
        let pad = 256. * f64::EPSILON * self.magnitude;
        std::array::from_fn(|i| {
            Vector3::new(
                if i & 1 == 0 {
                    self.lo[0] - pad
                } else {
                    self.hi[0] + pad
                },
                if i & 2 == 0 {
                    self.lo[1] - pad
                } else {
                    self.hi[1] + pad
                },
                0.,
            )
        })
    }

    fn text(&mut self, corners: [(f64, f64); 4]) -> Option<()> {
        for (x, y) in corners {
            self.add(x, y)?;
        }
        Some(())
    }

    fn block(
        &mut self,
        doc: &CadDocument,
        decode: &DocDecodeCtx,
        br: &BlockRecord,
        depth: usize,
        left: &mut usize,
    ) -> Option<()> {
        if depth > 8 || br.entity_handles.is_empty() || br.flags.is_xref || br.flags.is_xref_overlay
        {
            return None;
        }
        *left = left.checked_sub(br.entity_handles.len())?;
        for &id in &br.entity_handles {
            let e = doc.get_entity(id)?;
            if e.common().xdictionary_handle.is_some()
                || crate::text_decode::entity_has_invalid_coords(e)
            {
                return None;
            }
            if let Some(ins) = cad_kernel::as_insert(e) {
                let child = cad_kernel::resolve_insert_block(doc, ins)?;
                let child_base = cad_kernel::block_base_point(doc, &ins.block_name);
                let (cells, clamped) = cad_kernel::expand_insert_corner_cells_se3(
                    ins,
                    child_base,
                    None,
                    super::MAX_MINSERT_DIM,
                );
                if clamped || !cad_kernel::is_ocs_normal_standard_z(ins.normal) || ins.block_name.is_empty() {
                    return None;
                }
                let mut inner = Self::new();
                inner.add(child_base.x, child_base.y)?;
                inner.block(doc, decode, child, depth + 1, left)?;
                for cell in cells {
                    let m = cell.mat4;
                    if !m.0.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                    self.magnitude =
                        self.magnitude.max(m.0[3].abs()).max(m.0[7].abs()).max(
                            inner.magnitude * 2. * ins.x_scale().abs().max(ins.y_scale().abs()),
                        );
                    for p in inner.corners() {
                        let q = m.transform_point(p);
                        self.add(q.x, q.y)?;
                    }
                }
                for a in &ins.attributes {
                    if !cad_kernel::attrib_display_visible(a, doc.header.attribute_visibility) {
                        continue;
                    }
                    if a.common.xdictionary_handle.is_some()
                        || HostTextSyntax::of_attrib(a) == HostTextSyntax::MText
                    {
                        return None;
                    }
                    self.text(crate::attrib_visual_corners_2d(a, decode)?)?;
                }
                continue;
            }
            match e {
                EntityType::Line(l) => {
                    self.add(l.start.x, l.start.y)?;
                    self.add(l.end.x, l.end.y)?;
                }
                EntityType::Point(p) => self.add(p.location.x, p.location.y)?,
                EntityType::AttributeDefinition(t) if !t.flags.constant => continue,
                EntityType::Text(t) => self.text(crate::text_visual_corners_2d(t, decode)?)?,
                EntityType::MText(t) => {
                    // Abandon the whole window optimization on incomplete bounds.
                    // The ordinary walk reports the limit for visible cells only.
                    let source = crate::TextSource { doc, decode };
                    let Ok(Some(corners)) = crate::mtext_visual_corners_2d(t, source) else {
                        return None;
                    };
                    self.text(corners)?;
                }
                EntityType::Circle(_) | EntityType::Arc(_) | EntityType::Ellipse(_) => {
                    let m = Mat4::IDENTITY;
                    let arc = match e {
                        EntityType::Circle(c) => m.project_circle(
                            c.center,
                            c.radius,
                            c.normal,
                            0.,
                            std::f64::consts::TAU,
                        ),
                        EntityType::Arc(a) => m.project_circle(
                            a.center,
                            a.radius,
                            a.normal,
                            a.start_angle,
                            a.end_angle,
                        ),
                        EntityType::Ellipse(el) => m.project_ellipse(el),
                        _ => unreachable!(),
                    }?;
                    let (x, y, u, v) = arc.bbox()?;
                    self.add(x, y)?;
                    self.add(u, v)?;
                }
                EntityType::LwPolyline(p) if cad_kernel::is_ocs_normal_standard_z(p.normal) => {
                    *left = left.checked_sub(p.vertices.len())?;
                    for v in &p.vertices {
                        if v.bulge != 0. {
                            return None;
                        }
                        self.add(v.location.x, v.location.y)?;
                    }
                }
                EntityType::Hatch(h) if cad_kernel::is_ocs_normal_standard_z(h.normal) => {
                    for path in &h.paths {
                        *left = left.checked_sub(path.edges.len())?;
                        for edge in &path.edges {
                            match edge {
                                BoundaryEdge::Line(l) => {
                                    self.add(l.start.x, l.start.y)?;
                                    self.add(l.end.x, l.end.y)?;
                                }
                                BoundaryEdge::Polyline(p) => {
                                    *left = left.checked_sub(p.vertices.len())?;
                                    for v in &p.vertices {
                                        if v.z != 0. {
                                            return None;
                                        }
                                        self.add(v.x, v.y)?;
                                    }
                                }
                                _ => return None,
                            }
                        }
                    }
                }
                _ => return None,
            }
        }
        Some(())
    }
}

pub(super) fn points(
    ctx: &BuildCtx<'_>,
    ins: &Insert,
    br: &BlockRecord,
    parent: Mat4,
) -> Option<Vec<Vector3>> {
    if ctx.xclip.get(ins).is_some() || !cad_kernel::is_ocs_normal_standard_z(ins.normal) {
        return None;
    }
    let mut env = Envelope::new();
    let mut budget = 4096;
    if let Some(xr) = ctx.xrefs.get(&ins.block_name.to_ascii_lowercase()) {
        let model = xr.doc.block_records.get("*Model_Space")?;
        env.block(&xr.doc, &xr.decode_ctx, model, 1, &mut budget)?;
        let base = xr.doc.header.model_space_insertion_base;
        for corner in [&mut env.lo, &mut env.hi] {
            corner[0] -= base.x;
            corner[1] -= base.y;
        }
        env.magnitude = env.magnitude.max(base.x.abs()).max(base.y.abs());
    } else {
        env.block(ctx.doc, &ctx.decode_ctx, br, 1, &mut budget)?;
    }
    // Reject extreme inputs rather than prune away invalid-metric diagnostics.
    let scale = ins.x_scale().abs().max(ins.y_scale().abs())
        * (parent.0[0].abs() + parent.0[1].abs()).max(parent.0[4].abs() + parent.0[5].abs());
    let prod = env.magnitude * scale;
    if prod.is_nan() || prod >= crate::MAX_SAFE_COORD / 32768. {
        return None;
    }
    Some(env.corners().to_vec())
}
