//! Leaf-entity cluster visitors extracted from `scene_ir.rs::BuildCtx::visit_leaf_entity`.
//!
//! Pure kernel module (zero domain coupling, zero CJK/vendor lexicons): each helper receives
//! a pre-resolved [`LeafVisitCtx`] and emits normalized [`SceneEntity`] rows into `BuildCtx`.

use super::*;
use crate::explode::LocalGeometry;
use cad_kernel::mat2d::oriented_text_height_wcs;

mod underlay;
pub(super) use underlay::{split_reasons, unknown_extents_reason};

#[inline]
fn raw_text_if_formatted(raw: &str, display: &str) -> Option<Box<str>> {
    if raw != display && (cad_kernel::mtext::has_mtext_formatting(raw) || raw.contains("%%")) {
        Some(raw.into())
    } else {
        None
    }
}

/// Frame orientation for a text row with no extrusion of its own: its baseline is local +X
/// turned by `local_rot` and its up is local +Y, so only the placement can reflect it. Rows
/// that never set [`SceneEntity::text_frame_mirrored`] would read as unmirrored inside a
/// reflecting INSERT and stop stacking with native text there.
fn placement_frame_mirrored(mat: &SceneMat2D, local_rot: f64) -> bool {
    oriented_text_height_wcs(mat, acadrust::Vector3::UNIT_Z, local_rot, 1.0) < 0.0
}

/// Frame orientation for a text row that reports a fixed WCS baseline angle instead of the
/// projection of its own baseline (table cells and MULTILEADER rows report 0 degrees). The
/// flag is relative to the reported baseline, as [`SceneEntity::text_frame_mirrored`] says:
/// it is set when the placement sends local +Y to the right of that baseline. This is not
/// the placement's determinant sign: at a fixed 0 degree baseline `sx=-1` keeps local +Y
/// pointing up (unmirrored) while a half-turn points it down (mirrored), which is what keeps
/// two such rows of one block stacking in their authored order. The row's own extrusion is
/// not folded in, as for MTEXT (#1865).
pub(super) fn reported_baseline_frame_mirrored(mat: &SceneMat2D, reported_rot_rad: f64) -> bool {
    let (ux, uy) = mat.apply_vec(0.0, 1.0);
    let (sin, cos) = reported_rot_rad.sin_cos();
    let side = cos * uy - sin * ux;
    side.is_finite() && side < 0.0
}

/// The layout a scene build is native to. Model identity comes from the layout's block
/// record (`*Model_Space`), never from its tab label, which writers localize ("模型",
/// "Modelo") and which a paper tab may itself spell "Model".
#[derive(Clone, Copy)]
pub(super) struct NativeSpace<'b> {
    pub(super) name: &'b str,
    pub(super) is_model: bool,
}

/// Probe builds that never emit native leaves.
pub(super) const NO_NATIVE_SPACE: NativeSpace<'static> = NativeSpace { name: "", is_model: false };

pub(super) struct LeafVisitCtx<'b> {
    pub(super) world: Mat4,
    pub(super) mat: SceneMat2D,
    pub(super) layer: String,
    pub(super) space: &'b str,
    pub(super) block_path: &'b Arc<[String]>,
    pub(super) clips: &'b [ActiveClip],
    pub(super) handle: u64,
    pub(super) handle_hex: String,
    pub(super) etype: String,
}

impl<'a> BuildCtx<'a> {
    /// A visitor returns no box on failure, but its scene must not be published.
    pub(super) fn require_layout<T>(&mut self, result: Result<T, crate::CadError>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.layout_status = Err(error);
                None
            }
        }
    }

    pub(super) fn resolve_entity_line_style(
        &mut self,
        common: &EntityCommon,
        eff_layer: &str,
    ) -> (Option<f64>, Option<Arc<str>>) {
        let layer_state = cad_kernel::layer_table::get_ascii_ci(self.layer_states, eff_layer);
        let lw = common
            .line_weight
            .millimeters()
            .filter(|&v| v >= 0.0)
            .or_else(|| layer_state.and_then(|ls| ls.lineweight_mm));
        let raw_lt = common.linetype.trim();
        let eff_lt = if raw_lt.is_empty() || raw_lt.eq_ignore_ascii_case("BYLAYER") {
            layer_state.map(|ls| ls.linetype.trim()).unwrap_or("")
        } else {
            raw_lt
        };
        let lt = if eff_lt.is_empty()
            || eff_lt.eq_ignore_ascii_case("CONTINUOUS")
            || eff_lt.eq_ignore_ascii_case("BYLAYER")
            || eff_lt.eq_ignore_ascii_case("BYBLOCK")
        {
            None
        } else if let Some(existing) = self.linetype_intern.get(eff_lt) {
            Some(Arc::clone(existing))
        } else {
            let arc: Arc<str> = Arc::from(eff_lt);
            self.linetype_intern
                .insert(eff_lt.to_string(), Arc::clone(&arc));
            Some(arc)
        };
        (lw, lt)
    }

    pub(super) fn visit_point(
        &mut self,
        pt: &acadrust::entities::Point,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let (wx, wy) = leaf.world.apply_xyz_xy(pt.location.x, pt.location.y, pt.location.z);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let bbox = [wx, wy, wx, wy];
        self.push_entity(
            SceneEntity {
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: None,
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: 0.0,
                rotation_deg: 0.0,
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }

    pub(super) fn visit_infinite_line(
        &mut self,
        bx: f64,
        by: f64,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let (wx, wy) = leaf.mat.apply(bx, by);
        let bbox = [wx, wy, wx, wy];
        self.push_entity(
            SceneEntity {
                representation: Representation::InfiniteLineAnchor,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: None,
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: 0.0,
                rotation_deg: 0.0,
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }

    pub(super) fn visit_spline(
        &mut self,
        sp: &acadrust::entities::Spline,
        leaf: LeafVisitCtx<'_>,
        placed_parts: &mut Option<crate::curves::SplineControls>,
    ) -> Option<[f64; 4]> {
        let world = leaf.world;
        let xy = |plans: &mut crate::curves::SplinePlans| {
            plans.trace(sp, |p| {
                let (x, y) = world.apply_xyz_xy(p.x, p.y, p.z);
                acadrust::types::Vector3::new(x, y, 0.0)
            })
        };
        let traced = if leaf.space == self.native_space.name {
            match self.definitions.curves.splines().placed(sp, world) {
                Ok((trace, controls)) => {
                    *placed_parts = Some(controls);
                    Ok(trace)
                }
                // A vertical overflow need not invalidate a finite XY projection.
                Err("spline_nonfinite") => xy(self.definitions.curves.splines()),
                Err(reason) => Err(reason),
            }
        } else {
            xy(self.definitions.curves.splines())
        };
        let trace = match traced {
            Ok(trace) => trace,
            Err(reason) => {
                self.invalid_entities_skipped += 1;
                self.spline_errors.insert(reason);
                return None;
            }
        };
        let split = trace.parts.len() > 1;
        let closed = crate::curves::spline_closed(sp, trace.parts.len());
        let mut bounds: Option<[f64; 4]> = None;
        for part in trace.parts {
            if let Some(reason) = part.parameters.metric_error {
                self.spline_errors.insert("spline_metric_world_fallback");
                self.spline_errors.insert(reason);
            }
            let part_id = part.parameters.part_index;
            let pts: Vec<_> = part.points.into_iter().map(|p| [p.x, p.y]).collect();
            let bbox = bbox_from_points(&pts)?;
            bounds = Some(match bounds {
                None => bbox,
                Some(b) => [
                    b[0].min(bbox[0]),
                    b[1].min(bbox[1]),
                    b[2].max(bbox[2]),
                    b[3].max(bbox[3]),
                ],
            });
            let mut length = part.length_xy;
            if closed {
                let (a, b) = match part.parameters.metric_controls.as_deref() {
                    Some([a, .., b]) => ([a[0], a[1]], [b[0], b[1]]),
                    _ => (pts[0], pts[pts.len() - 1]),
                };
                length += (b[0] - a[0]).hypot(b[1] - a[1]);
            }
            let area = if closed {
                part.parameters
                    .signed_chord_area()
                    .unwrap_or_else(|| contour_signed_area(&pts))
                    .abs()
            } else {
                0.0
            };
            self.push_entity(
                SceneEntity {
                    handle: leaf.handle,
                    handle_hex: leaf.handle_hex.clone(),
                    etype: leaf.etype.clone(),
                    layer: leaf.layer.clone(),
                    space: leaf.space.to_string(),
                    block_path: Arc::clone(leaf.block_path),
                    sub_id: split.then(|| format!("span{part_id}")),
                    spline_map: Some(Box::new(part.parameters)),
                    bbox,
                    points: pts,
                    length,
                    area,
                    closed,
                    ..Default::default()
                },
                leaf.clips,
            );
        }
        bounds
    }

    pub(super) fn visit_helix(
        &mut self,
        hx: &acadrust::entities::Helix,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        use std::f64::consts::TAU;
        const MAX_SEGMENTS: usize = 512;
        const PER_TURN: usize = 24;

        let mut local = crate::curves::eval_spline_2d(&hx.spline);
        let mut representation = Representation::SampledHelix;
        let mut arc = None;
        if local.len() < 2 {
            let turns = hx.turns.abs();
            let r1 = hx.radius.abs();
            let sweep = if hx.handedness { TAU * turns } else { -TAU * turns };
            if turns == 0. || !sweep.is_finite() || !r1.is_finite() || r1 == 0. {
                *self.projection_errors.entry("helix_invalid_parameters").or_default() += 1;
                return None;
            }
            let requested = (turns * PER_TURN as f64).ceil() as usize;
            let steps = requested.clamp(16, MAX_SEGMENTS);
            let sampling_limited = requested > steps;
            if sampling_limited {
                *self.projection_errors.entry("helix_sampling_budget").or_default() += 1;
            }
            representation = Representation::HelixFallback { sampling_limited };
            let (cx, cy) = (hx.axis_base_point.x, hx.axis_base_point.y);
            let (dx, dy) = (hx.start_point.x - cx, hx.start_point.y - cy);
            let r0 = dx.hypot(dy);
            let a0 = dy.atan2(dx);
            // Keep the full sweep for metrics, including non-uniform INSERT transforms.
            if (r0 - r1).abs() <= f64::EPSILON * r0.max(r1) * 16. {
                arc = Some(crate::transform::ProjectedArc {
                    center: leaf.mat.apply(cx, cy),
                    u: leaf.mat.apply_vec(r0, 0.),
                    v: leaf.mat.apply_vec(0., r0),
                    start: a0,
                    sweep,
                });
            }
            local = (0..=steps)
                .map(|i| {
                    // Reserve one complete turn when downsampling. Otherwise a whole
                    // number of turns per step can collapse every sample to one point.
                    let phase = if !sampling_limited {
                        turns * (i as f64 / steps as f64)
                    } else if i <= PER_TURN {
                        i as f64 / PER_TURN as f64
                    } else {
                        let f = (i - PER_TURN) as f64 / (steps - PER_TURN) as f64;
                        1. + (turns - 1.) * f
                    };
                    let r = r0 + (r1 - r0) * (phase / turns);
                    let ang = a0 + sweep.signum() * TAU * phase.fract();
                    (cx + r * ang.cos(), cy + r * ang.sin())
                })
                .collect();
        }
        let pts: Vec<[f64; 2]> = local
            .into_iter()
            .map(|(x, y)| {
                let (wx, wy) = leaf.mat.apply(x, y);
                [wx, wy]
            })
            .collect();
        let (bbox, len) = if let Some(arc) = arc {
            let (x0, y0, x1, y1) = arc.bbox()?;
            ([x0, y0, x1, y1], ArcMetric::xy(arc.u, arc.v).length(arc.start, arc.sweep))
        } else {
            (bbox_from_points(&pts)?, polyline_perimeter(&pts, false))
        };
        self.push_entity(
            SceneEntity {
                representation,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: "HELIX".to_string(),
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: None,
                points: pts,
                length: len,
                area: 0.0,
                closed: false,
                height: 0.0,
                rotation_deg: 0.0,
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }

    pub(super) fn visit_hatch(
        &mut self,
        h: &acadrust::entities::Hatch,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let plane = crate::hatch_plane(h, &leaf.world);
        let (all_pts, mut paths, hatch_geom, area) = measure_hatch(h, &plane, &mut self.hatch_overlay);
        let bbox = bbox_from_points(&all_pts)?;
        let perimeter =
            hatch_perimeter(h, &SceneMat2D::projected(plane), &hatch_geom.boundary_loops, &paths);
        paths.perimeter = Some(Ok(perimeter));
        self.push_entity(
            SceneEntity {
                representation: Representation::HatchBoundary,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: None,
                points: all_pts,
                hatch_paths: Some(paths),
                hatch: Some(hatch_geom),
                length: 0.0,
                area,
                closed: true,
                height: 0.0,
                rotation_deg: 0.0,
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }

    pub(super) fn visit_text(&mut self, t: &Text, leaf: LeafVisitCtx<'_>) -> Option<[f64; 4]> {
        let font = resolve_style_font(self.style_fonts, &t.style);
        let txt = self
            .decode_ctx
            .resolve_entity_field_text(
                self.doc,
                t.common.xdictionary_handle,
                font,
                crate::decode_ctx::HostTextSyntax::SingleLine,
            )
            .filter(|s| s != "####")
            .unwrap_or_else(|| self.decode_ctx.decode_text(&t.value, font));
        let txt = crate::decode_ctx::single_line_visible_text(&txt)?.to_string();
        let (ox, oy) = crate::text_anchor_ocs(t);
        let (wx, wy) = leaf.mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let rot_rad = effective_text_rotation_wcs_rad(&leaf.mat, t.normal, t.rotation);
        let signed_height = oriented_text_height_wcs(&leaf.mat, t.normal, t.rotation, t.height);
        let bbox = crate::text_visual_corners_2d_with_font(t, &self.decode_ctx, font)
            .and_then(|corners| {
                let wpts: Vec<[f64; 2]> = corners
                    .into_iter()
                    .map(|(cx, cy)| {
                        let (x, y) = leaf.mat.apply(cx, cy);
                        [x, y]
                    })
                    .collect();
                bbox_from_points(&wpts)
            })
            .unwrap_or([wx, wy, wx, wy]);
        self.push_entity(
            SceneEntity {
                representation: Representation::TextAnchor,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: Some(txt),
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: signed_height.abs(),
                text_frame_mirrored: signed_height < 0.0,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }

    pub(super) fn visit_mtext(&mut self, m: &MText, leaf: LeafVisitCtx<'_>) -> Option<[f64; 4]> {
        let font = resolve_style_font(self.style_fonts, &m.style);
        let field = self
            .decode_ctx
            .resolve_entity_field_text(
                self.doc,
                m.common.xdictionary_handle,
                font,
                crate::decode_ctx::HostTextSyntax::MText,
            )
            .filter(|s| s != "####");
        let value = field.as_deref().unwrap_or(&m.value);
        let source = crate::TextSource { doc: self.doc, decode: &self.decode_ctx };
        let bounds = self.require_layout(crate::checked_mtext_value_corners_2d(m, value, source, font))?;
        let txt = field.unwrap_or_else(|| self.decode_ctx.strip_mtext(&m.value, font));
        if txt.is_empty() {
            return None;
        }
        // DXF spec: MTEXT insertion_point (group codes 10/20/30) is already in WCS (not OCS).
        let (ox, oy) = (m.insertion_point.x, m.insertion_point.y);
        let (wx, wy) = leaf.mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        // MTEXT group 11 is a WCS vector. The reader also resolves group 50 to WCS.
        // The extrusion is not folded into the frame sign yet: layout and bbox also assume
        // a +Z up vector, so all of them change together (#1865).
        let rot_rad = effective_text_rotation_wcs_rad(
            &leaf.mat,
            acadrust::Vector3::UNIT_Z,
            crate::mtext_layout::mtext_rotation(m),
        );
        let signed_height = oriented_text_height_wcs(
            &leaf.mat,
            acadrust::Vector3::UNIT_Z,
            crate::mtext_layout::mtext_rotation(m),
            m.height,
        );
        let _ = AttachmentPoint::MiddleCenter;
        let bbox = bounds
            .and_then(|corners| {
                let wpts: Vec<[f64; 2]> = corners
                    .into_iter()
                    .map(|(cx, cy)| {
                        let (x, y) = leaf.mat.apply(cx, cy);
                        [x, y]
                    })
                    .collect();
                bbox_from_points(&wpts)
            })
            .unwrap_or([wx, wy, wx, wy]);
        let raw_text = raw_text_if_formatted(&m.value, &txt);
        self.push_entity(
            SceneEntity {
                representation: Representation::TextAnchor,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: Some(txt),
                raw_text,
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: signed_height.abs(),
                text_frame_mirrored: signed_height < 0.0,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }

    pub(super) fn visit_attrib(
        &mut self,
        att: &AttributeEntity,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        if !cad_kernel::attrib_display_visible(att, self.doc.header.attribute_visibility) {
            return None;
        }
        let font = resolve_style_font(self.style_fonts, &att.text_style);
        let txt = self.decode_ctx.extract_attrib_text(self.doc, att, font);
        if txt.is_empty() {
            return None;
        }
        let (ox, oy) = crate::geometry_core::attrib_anchor_xy(att);
        let (wx, wy) = leaf.mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let rot_rad = effective_text_rotation_wcs_rad(&leaf.mat, att.normal, att.rotation);
        let signed_height = oriented_text_height_wcs(&leaf.mat, att.normal, att.rotation, att.height);
        let bbox = crate::attrib_visual_corners_2d_with_font(att, &self.decode_ctx, font)
            .and_then(|corners| {
                let wpts: Vec<[f64; 2]> = corners
                    .into_iter()
                    .map(|(cx, cy)| {
                        let (x, y) = leaf.mat.apply(cx, cy);
                        [x, y]
                    })
                    .collect();
                bbox_from_points(&wpts)
            })
            .unwrap_or([wx, wy, wx, wy]);
        self.push_entity(
            SceneEntity {
                representation: Representation::TextAnchor,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: Some(txt),
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: signed_height.abs(),
                text_frame_mirrored: signed_height < 0.0,
                rotation_deg: rot_rad.to_degrees(),
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }

    pub(super) fn visit_attdef(
        &mut self,
        attdef: &acadrust::entities::AttributeDefinition,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let emit_const = !leaf.block_path.is_empty();
        let raw_val = match attdef_value(attdef, emit_const) {
            Ok(value) => value,
            Err(_) => return None,
        };
        let font = resolve_style_font(self.style_fonts, &attdef.text_style);
        let txt = self
            .decode_ctx
            .extract_attdef_text(self.doc, attdef, font, raw_val);
        if txt.is_empty() {
            return None;
        }
        // Anchor and box follow the ATTRIB rule render uses for the same ATTDEF (#1233).
        let placed = acadrust::entities::AttributeEntity::from_definition(
            attdef,
            Some(raw_val.to_owned()),
        );
        let (ox, oy) = crate::geometry_core::attrib_anchor_xy(&placed);
        let (wx, wy) = leaf.mat.apply(ox, oy);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let corners = crate::attrib_visual_corners_2d_with_font(&placed, &self.decode_ctx, font)
            .and_then(|corners| {
                let wpts: Vec<[f64; 2]> = corners
                    .into_iter()
                    .map(|(cx, cy)| {
                        let (x, y) = leaf.mat.apply(cx, cy);
                        [x, y]
                    })
                    .collect();
                bbox_from_points(&wpts)
            });
        let bbox = corners.unwrap_or_else(|| {
            // Keep the approximate axis-aligned box separate from the reported glyph height.
            let box_height = attdef.height.abs() * leaf.mat.scale_est().max(1e-9);
            let h_eff = box_height.max(1e-12);
            let w = cad_kernel::estimate_cad_text_width(&txt, h_eff, attdef.width_factor.abs().max(0.1));
            [wx, wy, wx + w.max(box_height * 0.5), wy + h_eff]
        });
        let attdef_rot_deg =
            effective_text_rotation_wcs_rad(&leaf.mat, attdef.normal, attdef.rotation).to_degrees();
        let signed_height = oriented_text_height_wcs(&leaf.mat, attdef.normal, attdef.rotation, attdef.height);
        self.push_entity(
            SceneEntity {
                representation: Representation::TextAnchor,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: if emit_const { "ATTRIB" } else { "ATTDEF" }.to_string(),
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: Some(txt),
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: signed_height.abs(),
                text_frame_mirrored: signed_height < 0.0,
                rotation_deg: attdef_rot_deg,
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }

    pub(super) fn visit_shape(
        &mut self,
        shp: &acadrust::entities::Shape,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let pts = crate::geometry_core::shape_placeholder_points(shp, &leaf.world);
        let bbox = cad_kernel::geom2d::bbox_from_points(&pts)?;
        let lbl = shp.shape_name.trim();
        self.push_entity(
            SceneEntity {
                representation: Representation::ShapeAnchor,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: "SHAPE".to_string(),
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: (!lbl.is_empty()).then(|| lbl.to_string()),
                points: pts.to_vec(),
                length: 0.0,
                area: 0.0,
                closed: true,
                height: 0.0,
                rotation_deg: shp.rotation.to_degrees(),
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }

    pub(super) fn visit_tolerance(
        &mut self,
        tol: &acadrust::entities::Tolerance,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let txt = crate::protocol::tolerance_display(&self.decode_ctx, &tol.text);
        let (wx, wy) = leaf.mat.apply(tol.insertion_point.x, tol.insertion_point.y);
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let source = crate::TextSource { doc: self.doc, decode: &self.decode_ctx };
        let frame = crate::geometry_core::tolerance::Layout::new(tol, source);
        let h = (frame.text_h * leaf.mat.scale_est()).max(1e-12);
        let rot_rad = effective_text_rotation_wcs_rad(
            &leaf.mat,
            acadrust::types::Vector3::UNIT_Z,
            frame.rotation,
        );
        let (x0, y0, x1, y1) = frame.bounds(|x, y| leaf.mat.apply(x, y))?;
        let bbox = [x0, y0, x1, y1];
        let raw_text = (!tol.text.is_empty()).then(|| tol.text.as_str().into());
        self.push_entity(
            SceneEntity {
                representation: Representation::Tolerance,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: (!txt.is_empty()).then_some(txt),
                raw_text,
                points: vec![[wx, wy]],
                length: 0.0,
                area: 0.0,
                closed: false,
                height: h,
                rotation_deg: rot_rad.to_degrees(),
                text_frame_mirrored: placement_frame_mirrored(&leaf.mat, frame.rotation),
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }

    pub(super) fn visit_table(
        &mut self,
        tbl: &acadrust::entities::Table,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        // Use the exact same `MergedTableLayout` (honoring `horizontal_direction`,
        // row flow direction, and merges) for BOTH `ACAD_TABLE` extent bbox and
        // `ACAD_TABLE_CELL` boxes so query/inspect/render agree (#5.5).
        let layout_opt =
            crate::hatch_table::MergedTableLayout::from_table_with_doc(Some(self.doc), tbl);
        let mat = leaf.mat;
        let fallback_extent = || -> Option<(Vec<[f64; 2]>, [f64; 4])> {
            let (wx, wy) = mat.apply(tbl.insertion_point.x, tbl.insertion_point.y);
            let w: f64 = tbl.columns.iter().map(|col| col.width.max(0.0)).sum();
            let h: f64 = tbl.rows.iter().map(|row| row.height.max(0.0)).sum();
            let (wx2, wy2) = mat.apply(tbl.insertion_point.x + w, tbl.insertion_point.y - h);
            let pts = vec![[wx, wy], [wx2, wy2]];
            let bb = bbox_from_points(&pts)?;
            Some((pts, bb))
        };
        let (pts, bbox) = if let Some(ref layout) = layout_opt {
            let nr = layout.ys.len().saturating_sub(1);
            let nc = layout.xs.len().saturating_sub(1);
            let mut x0 = f64::INFINITY;
            let mut y0 = f64::INFINITY;
            let mut x1 = f64::NEG_INFINITY;
            let mut y1 = f64::NEG_INFINITY;
            if nr > 0 && nc > 0 {
                for &(r, c) in &[(0, 0), (0, nc - 1), (nr - 1, 0), (nr - 1, nc - 1)] {
                    let cb = layout.cell_bounds(r, c, |x, y| mat.apply(x, y));
                    x0 = x0.min(cb[0]);
                    y0 = y0.min(cb[1]);
                    x1 = x1.max(cb[2]);
                    y1 = y1.max(cb[3]);
                }
            }
            if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                (vec![[x0, y0], [x1, y1]], [x0, y0, x1, y1])
            } else {
                fallback_extent()?
            }
        } else {
            fallback_extent()?
        };
        self.push_entity(
            SceneEntity {
                representation: Representation::TableExtent,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex.clone(),
                etype: leaf.etype,
                layer: leaf.layer.clone(),
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                text: None,
                points: pts,
                length: 0.0,
                area: 0.0,
                closed: false,
                height: 0.0,
                rotation_deg: 0.0,
                ..Default::default()
            },
            leaf.clips,
        );
        // Emit individual non-empty table cells as ACAD_TABLE_CELL text entities so
        // `query --type ANY_TEXT` matches `inspect.texts_total` losslessly.
        let Some(layout) = layout_opt else {
            return Some(bbox);
        };
        // Cells report a fixed 0 degree WCS baseline, so their frame flag is relative to that
        // baseline: `sy=-1` mirrors them (and they agree with an unrotated TEXT in the same
        // block), while `sx=-1` does not, since local +Y still points up. The table's own
        // extrusion is not folded in, as for MTEXT (#1865).
        let cell_frame_mirrored = reported_baseline_frame_mirrored(&mat, 0.0);
        for (r_idx, row) in tbl.rows.iter().enumerate() {
            let rh = (layout.ys[r_idx + 1] - layout.ys[r_idx]).abs();
            for (c_idx, cell) in row.cells.iter().enumerate() {
                let ctxt = crate::resolve_table_cell_text(self.doc, tbl.common.handle, cell);
                if !ctxt.is_empty() {
                    let cell_bb = layout.cell_bounds(r_idx, c_idx, |x, y| mat.apply(x, y));
                    let cx = 0.5 * (cell_bb[0] + cell_bb[2]);
                    let cy = 0.5 * (cell_bb[1] + cell_bb[3]);
                    self.push_entity(
                        SceneEntity {
                            representation: Representation::TableCell,
                            handle: leaf.handle,
                            handle_hex: leaf.handle_hex.clone(),
                            etype: "ACAD_TABLE_CELL".to_string(),
                            layer: leaf.layer.clone(),
                            space: leaf.space.to_string(),
                            block_path: Arc::clone(leaf.block_path),
                            sub_id: Some(format!("r{r_idx}c{c_idx}")),
                            bbox: cell_bb,
                            text: Some(ctxt),
                            points: vec![[cx, cy]],
                            length: 0.0,
                            area: 0.0,
                            closed: false,
                            height: (rh * mat.scale_est()).abs(),
                            rotation_deg: 0.0,
                            text_frame_mirrored: cell_frame_mirrored,
                            ..Default::default()
                        },
                        leaf.clips,
                    );
                }
            }
        }
        Some(bbox)
    }

    pub(super) fn visit_exploded_3d_or_mline(
        &mut self,
        e: &'a EntityType,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let (exploded, complete) = self.surfaces.expand(e);
        if !complete {
            let reason = if matches!(e, EntityType::MLine(_)) {
                "mline_projection_incomplete"
            } else {
                "acis_projection_incomplete"
            };
            *self.projection_errors.entry(reason).or_default() += 1;
        }
        let cam = cad_kernel::transform::OrthoCamera3D::from_linear_transform(&leaf.world);
        let mut merged_bbox: Option<[f64; 4]> = None;
        let mut area_omitted = false;
        if let (EntityType::Region(_), LocalGeometry::Original(region)) = (e, &exploded) {
            let faces = region_area::face_rows(region, &leaf.world);
            area_omitted = faces.is_none();
            for (face, geometry) in faces.into_iter().flatten().enumerate() {
                let bb = geometry.bbox;
                merged_bbox = Some(merged_bbox.map_or(bb, |prev| union_box(prev, bb)));
                self.push_entity(
                    SceneEntity {
                        representation: Representation::Exploded { complete },
                        handle: leaf.handle,
                        handle_hex: leaf.handle_hex.clone(),
                        etype: leaf.etype.clone(),
                        layer: leaf.layer.clone(),
                        space: leaf.space.to_string(),
                        sub_id: Some(format!("face/{face}")),
                        block_path: Arc::clone(leaf.block_path),
                        ..geometry
                    },
                    leaf.clips,
                );
            }
            if merged_bbox.is_some() {
                return merged_bbox;
            }
        }
        let separate_conics = matches!(e, EntityType::Solid3D(_));
        if separate_conics {
            let m = leaf.world;
            for (part, el) in exploded.conics() {
                if cad_kernel::request_ctx::request_cancelled() {
                    return None;
                }
                let Some(geometry) = m
                    .project_ellipse(el)
                    .and_then(|arc| conic_geometry(arc, &mut self.definitions.curves))
                else {
                    self.invalid_entities_skipped += 1;
                    continue;
                };
                let bb = geometry.bbox;
                merged_bbox = Some(merged_bbox.map_or(bb, |prev| union_box(prev, bb)));
                self.push_entity(
                    SceneEntity {
                        representation: Representation::Exploded { complete },
                        handle: leaf.handle,
                        handle_hex: leaf.handle_hex.clone(),
                        etype: leaf.etype.clone(),
                        layer: leaf.layer.clone(),
                        space: leaf.space.to_string(),
                        sub_id: Some(exploded.sub_id(part, 0)),
                        block_path: Arc::clone(leaf.block_path),
                        ..geometry
                    },
                    leaf.clips,
                );
            }
        }
        for (part, fragment, (mut world_pts, sub_closed)) in
            exploded.projected(&cam, separate_conics)
        {
            if cad_kernel::request_ctx::request_cancelled() {
                return None;
            }
            world_pts.retain_mut(|p| {
                p[0] += leaf.mat.tx;
                p[1] += leaf.mat.ty;
                p[0].is_finite() && p[1].is_finite()
            });
            if world_pts.len() < 2 {
                continue;
            }
            let Some(sub_bbox) = bbox_from_points(&world_pts) else {
                continue;
            };
            let mut seg_len = polyline_perimeter(&world_pts, false);
            let is_closed = sub_closed && world_pts.len() >= 3;
            if is_closed {
                let first = world_pts[0];
                let last = world_pts[world_pts.len() - 1];
                let d_close = (first[0] - last[0]).hypot(first[1] - last[1]);
                if d_close > cad_kernel::ScaleContext::ring_close_eps(&world_pts) {
                    seg_len += d_close;
                }
            }
            let seg_area = if is_closed {
                contour_signed_area(&world_pts).abs()
            } else {
                0.0
            };
            merged_bbox = Some(merged_bbox.map_or(sub_bbox, |bb| union_box(bb, sub_bbox)));
            self.push_entity(
                SceneEntity {
                    representation: Representation::Exploded { complete },
                    handle: leaf.handle,
                    handle_hex: leaf.handle_hex.clone(),
                    etype: leaf.etype.clone(),
                    layer: leaf.layer.clone(),
                    space: leaf.space.to_string(),
                    block_path: Arc::clone(leaf.block_path),
                    bbox: sub_bbox,
                    sub_id: Some(exploded.sub_id(part, fragment)),
                    text: None,
                    points: world_pts,
                    length: seg_len,
                    area: seg_area,
                    closed: is_closed,
                    height: 0.0,
                    rotation_deg: 0.0,
                    area_omitted,
                    ..Default::default()
                },
                leaf.clips,
            );
        }
        if area_omitted {
            region_area::OmittedRegions::count(&mut self.projection_errors, merged_bbox.is_some());
        }
        merged_bbox
    }

    pub(super) fn visit_custom_or_proxy(
        &mut self,
        e: &EntityType,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        // Dual-track contract matching `normalize.rs`: prefer real non-placeholder AcGi
        // proxy graphics independently per channel (strokes vs texts) so partial proxy
        // polylines never suppress decoded custom texts and real strokes are never doubled.
        let pf = crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, &self.decode_ctx);
        let proxy_res = pf
            .as_ref()
            .map(|p| self.visit_proxy_real_graphics(p, &leaf))
            .unwrap_or_default();
        let dec_bbox = self.visit_decoded_custom_entity(
            e,
            &leaf,
            proxy_res.emitted_strokes,
            proxy_res.emitted_texts,
        );
        let merged = merge_bbox_opt(proxy_res.bbox, dec_bbox);
        if merged.is_some() {
            return merged;
        }
        self.visit_proxy_extent(pf.as_ref()?, leaf)
    }

    /// Model-space identity of a leaf: it belongs to this build's native space and that
    /// space is the `*Model_Space` block record. Viewport-projected leaves (`<layout>:VP<n>`)
    /// and paper tabs stay paper even when a writer labels them "Model", and a localized
    /// model tab ("模型", "Modelo") stays model.
    fn leaf_in_model_space(&self, leaf: &LeafVisitCtx<'_>) -> bool {
        self.native_space.is_model && leaf.space == self.native_space.name
    }

    fn visit_decoded_custom_entity(
        &mut self,
        e: &EntityType,
        leaf: &LeafVisitCtx<'_>,
        skip_strokes: bool,
        skip_texts: bool,
    ) -> Option<[f64; 4]> {
        let dec =
            crate::protocol::decode_single_custom_dxf_entity_scaled(e, self.doc.header.dim_scale)?;
        let is_paper = !self.leaf_in_model_space(leaf);
        let mut renderable = dec.renderable(self.doc.header.dim_scale, is_paper);
        if renderable.strokes.is_empty() && renderable.texts.is_empty() {
            renderable = fallback_decoded_renderable(
                &dec,
                self.doc.header.dim_scale,
                leaf,
                is_paper,
            );
        }
        self.emit_decoded_renderable(&dec, renderable, leaf, (skip_strokes, skip_texts))
    }

    fn emit_decoded_renderable(
        &mut self,
        dec: &crate::protocol::DecodedCustomEntity,
        renderable: crate::protocol::DecodedCustomRenderable,
        leaf: &LeafVisitCtx<'_>,
        skip: (bool, bool),
    ) -> Option<[f64; 4]> {
        let (skip_strokes, skip_texts) = skip;
        let has_texts = !renderable.texts.is_empty();
        let mut merged_bbox: Option<[f64; 4]> = None;
        if !skip_strokes && !renderable.strokes.is_empty() {
            let mut all_pts: Vec<[f64; 2]> = Vec::new();
            let mut total_len = 0.0;
            let mut single_area = 0.0;
            let mut single_closed = false;
            let stroke_count = renderable.strokes.len();
            for stroke in &renderable.strokes {
                if stroke.points.len() < 2 {
                    continue;
                }
                let wpts: Vec<[f64; 2]> = stroke
                    .points
                    .iter()
                    .filter_map(|&[x, y]| {
                        let (wx, wy) = leaf.mat.apply(x, y);
                        (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
                    })
                    .collect();
                if wpts.len() < 2 {
                    continue;
                }
                total_len += polyline_perimeter(&wpts, stroke.closed);
                if stroke_count == 1 && stroke.closed {
                    single_closed = true;
                    single_area = contour_signed_area(&wpts).abs();
                }
                all_pts.extend(wpts);
            }
            if let Some(bbox) = bbox_from_points(&all_pts) {
                let geom_text = if has_texts || skip_texts {
                    None
                } else {
                    dec.label.clone().filter(|s| !s.trim().is_empty())
                };
                merged_bbox = merge_bbox_opt(merged_bbox, Some(bbox));
                self.push_entity(
                    SceneEntity {
                        representation: Representation::DecodedProxy,
                        handle: leaf.handle,
                        handle_hex: leaf.handle_hex.clone(),
                        etype: dec.dxf_class.clone(),
                        layer: leaf.layer.clone(),
                        space: leaf.space.to_string(),
                        block_path: Arc::clone(leaf.block_path),
                        bbox,
                        text: geom_text,
                        points: all_pts,
                        length: total_len,
                        area: single_area,
                        closed: single_closed,
                        height: 0.0,
                        rotation_deg: dec.rotation_deg.unwrap_or(0.0),
                        ..Default::default()
                    },
                    leaf.clips,
                );
            }
        }
        if !skip_texts && has_texts {
            let single_text_kind = matches!(dec.kind, crate::protocol::CustomEntityKind::Text)
                && renderable.texts.len() == 1;
            let is_dim = dec.dimension_chain().is_some()
                || matches!(dec.kind, crate::protocol::CustomEntityKind::Dimension);
            for (t_idx, span) in renderable.texts.iter().enumerate() {
                let txt = span.text.trim();
                if txt.is_empty()
                    || self.proxy_banners.is_proxy_banner(txt, &dec.dxf_class)
                    || !span.anchor[0].is_finite()
                    || !span.anchor[1].is_finite()
                    || !span.height.is_finite()
                    || span.height <= 0.0
                {
                    continue;
                }
                let (wx, wy) = leaf.mat.apply(span.anchor[0], span.anchor[1]);
                if !wx.is_finite() || !wy.is_finite() {
                    continue;
                }
                // Same baseline as the rotation below, so height and bbox agree under a
                // nonuniform INSERT (#1057). The sign records which side of that baseline the
                // span's up vector projects to, as for native text rows.
                let signed_height = oriented_text_height_wcs(
                    &leaf.mat,
                    acadrust::Vector3::UNIT_Z,
                    span.rotation_rad,
                    span.height,
                );
                let h = signed_height.abs();
                let base_rot =
                    cad_kernel::mat2d::effective_text_rotation_rad(&leaf.mat, 1.0, span.rotation_rad);
                let rot_rad = if is_dim {
                    crate::protocol::upright_rotation_rad(base_rot)
                } else {
                    base_rot
                };
                // Turning a dimension label upright reverses the reported baseline, which moves
                // the projected up vector to its other side.
                let turned = (rot_rad - base_rot).cos() < 0.0;
                let text_frame_mirrored = (signed_height < 0.0) != turned;
                let (bbox, anchors) =
                    custom_span_bbox_and_anchors(txt, [wx, wy], h, rot_rad, (span.align_x, span.align_y));
                merged_bbox = merge_bbox_opt(merged_bbox, Some(bbox));
                self.push_entity(
                    SceneEntity {
                        representation: Representation::TextAnchor,
                        handle: leaf.handle,
                        handle_hex: leaf.handle_hex.clone(),
                        etype: dec.dxf_class.clone(),
                        layer: leaf.layer.clone(),
                        space: leaf.space.to_string(),
                        block_path: Arc::clone(leaf.block_path),
                        sub_id: (!single_text_kind).then(|| format!("t{t_idx}")),
                        bbox,
                        text: Some(txt.to_string()),
                        points: anchors,
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: h,
                        rotation_deg: rot_rad.to_degrees(),
                        text_frame_mirrored,
                        custom_decoded_text: true,
                        ..Default::default()
                    },
                    leaf.clips,
                );
            }
        }
        merged_bbox
    }

    fn visit_proxy_real_graphics(
        &mut self,
        pf: &crate::fidelity_ext::ProxyFallback,
        leaf: &LeafVisitCtx<'_>,
    ) -> ProxyEmitResult {
        if pf.is_placeholder {
            return ProxyEmitResult::default();
        }
        let mut res = ProxyEmitResult::default();
        for (index, poly) in pf.polylines.iter().enumerate() {
            let wpts: Vec<[f64; 2]> = poly
                .iter()
                .filter_map(|&(x, y)| {
                    let (wx, wy) = leaf.mat.apply(x, y);
                    (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
                })
                .collect();
            if wpts.len() >= 2 {
                if let Some(pb) = bbox_from_points(&wpts) {
                    let seg_len = polyline_perimeter(&wpts, false);
                    res.bbox = merge_bbox_opt(res.bbox, Some(pb));
                    res.emitted_strokes = true;
                    self.push_entity(
                        SceneEntity {
                            representation: Representation::ProxyStroke,
                            handle: leaf.handle,
                            handle_hex: leaf.handle_hex.clone(),
                            etype: "ACAD_PROXY_ENTITY".to_string(),
                            sub_id: Some(format!("p{index:08X}")),
                            layer: leaf.layer.clone(),
                            space: leaf.space.to_string(),
                            block_path: Arc::clone(leaf.block_path),
                            bbox: pb,
                            text: None,
                            points: wpts,
                            length: seg_len,
                            area: 0.0,
                            closed: false,
                            height: 0.0,
                            rotation_deg: 0.0,
                            ..Default::default()
                        },
                        leaf.clips,
                    );
                }
            }
        }
        let p_text_etype = crate::proxy_text_etype(&pf.class_name);
        // Render and inspect admit proxy texts by this same rule.
        let annotations = pf.annotations(&leaf.mat, &self.decode_ctx, &self.proxy_banners);
        // Proxy texts have no angle or extrusion of their own: the baseline is local +X and up
        // is local +Y, so only the placement can reflect the frame.
        let proxy_frame_mirrored = placement_frame_mirrored(&leaf.mat, 0.0);
        for ann in annotations.texts {
            let (tb, _) = custom_span_bbox_and_anchors(
                &ann.text,
                ann.anchor_world,
                ann.height_world,
                ann.rotation_rad,
                (0.0, 0.0),
            );
            res.bbox = merge_bbox_opt(res.bbox, Some(tb));
            res.emitted_texts = true;
            let raw_text = raw_text_if_formatted(&pf.texts[ann.index].3, &ann.text);
            self.push_entity(
                SceneEntity {
                    representation: Representation::ProxyText,
                    handle: leaf.handle,
                    handle_hex: leaf.handle_hex.clone(),
                    etype: p_text_etype.to_string(),
                    layer: leaf.layer.clone(),
                    space: leaf.space.to_string(),
                    block_path: Arc::clone(leaf.block_path),
                    sub_id: Some(format!("t{}", ann.index)),
                    bbox: tb,
                    text: Some(ann.text),
                    raw_text,
                    points: vec![ann.anchor_world],
                    length: 0.0,
                    area: 0.0,
                    closed: false,
                    height: ann.height_world,
                    rotation_deg: ann.rotation_rad.to_degrees(),
                    text_frame_mirrored: proxy_frame_mirrored,
                    ..Default::default()
                },
                leaf.clips,
            );
        }
        res
    }

    fn visit_proxy_extent(
        &mut self,
        pf: &crate::fidelity_ext::ProxyFallback,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let ((x0, y0), (x1, y1)) = pf.bounds?;
        let is_zero =
            x0.abs() < 1e-12 && y0.abs() < 1e-12 && x1.abs() < 1e-12 && y1.abs() < 1e-12;
        if is_zero {
            return None;
        }
        let corners = [
            leaf.mat.apply(x0, y0),
            leaf.mat.apply(x1, y0),
            leaf.mat.apply(x1, y1),
            leaf.mat.apply(x0, y1),
        ];
        let pts: Vec<[f64; 2]> = corners.into_iter().map(|(x, y)| [x, y]).collect();
        let bb = bbox_from_points(&pts)?;
        self.push_entity(
            SceneEntity {
                representation: Representation::ProxyExtent,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: "ACAD_PROXY_ENTITY".to_string(),
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox: bb,
                text: None,
                points: pts,
                length: 0.0,
                area: 0.0,
                closed: false,
                height: 0.0,
                rotation_deg: 0.0,
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bb)
    }

    pub(super) fn visit_ole2frame(
        &mut self,
        ole: &acadrust::entities::Ole2Frame,
        e: &EntityType,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let c0 = ole.upper_left_corner;
        let c1 = ole.lower_right_corner;
        let raw = if c0.x.is_finite()
            && c0.y.is_finite()
            && c1.x.is_finite()
            && c1.y.is_finite()
        {
            [
                c0.x.min(c1.x),
                c0.y.min(c1.y),
                c0.x.max(c1.x),
                c0.y.max(c1.y),
            ]
        } else {
            let bb = e.bounding_box();
            [bb.min.x, bb.min.y, bb.max.x, bb.max.y]
        };
        if raw.iter().all(|v| v.is_finite()) {
            let corners = [
                leaf.mat.apply(raw[0], raw[1]),
                leaf.mat.apply(raw[2], raw[1]),
                leaf.mat.apply(raw[2], raw[3]),
                leaf.mat.apply(raw[0], raw[3]),
            ];
            let pts: Vec<[f64; 2]> = corners.into_iter().map(|(x, y)| [x, y]).collect();
            if let Some(bbox) = bbox_from_points(&pts) {
                if bbox.iter().all(|&v| crate::coord_is_valid(v))
                    && (leaf.clips.is_empty() || self.passes_clips(leaf.clips, bbox))
                {
                    let src_app = ole.source_application.trim();
                    self.ole_frames.push(OleFrameRef {
                        source_document_id: self.source_document_id,
                        handle: leaf.handle,
                        handle_hex: leaf.handle_hex.clone(),
                        layer: leaf.layer.clone(),
                        space: leaf.space.to_string(),
                        insert_handle_path: self.insert_handle_stack.clone(),
                        bbox,
                        source_application: (!src_app.is_empty()).then(|| src_app.to_string()),
                    });
                }
            }
        }
        self.visit_fallback_bbox(e, leaf)
    }

    pub(super) fn visit_fallback_bbox(
        &mut self,
        e: &EntityType,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        if let EntityType::Underlay(underlay) = e {
            return self.visit_underlay(underlay, leaf);
        }
        let bb = e.bounding_box();
        let is_zero = bb.min.x.abs() < 1e-12
            && bb.min.y.abs() < 1e-12
            && bb.max.x.abs() < 1e-12
            && bb.max.y.abs() < 1e-12;
        let raw = [bb.min.x, bb.min.y, bb.max.x, bb.max.y];
        if !is_zero && raw.iter().all(|v| v.is_finite()) {
            let corners = [
                leaf.mat.apply(raw[0], raw[1]),
                leaf.mat.apply(raw[2], raw[1]),
                leaf.mat.apply(raw[2], raw[3]),
                leaf.mat.apply(raw[0], raw[3]),
            ];
            let pts: Vec<[f64; 2]> = corners.into_iter().map(|(x, y)| [x, y]).collect();
            if let Some(bbox) = bbox_from_points(&pts) {
                self.push_entity(
                    SceneEntity {
                        representation: Representation::BoundingBox,
                        handle: leaf.handle,
                        handle_hex: leaf.handle_hex,
                        etype: leaf.etype,
                        layer: leaf.layer,
                        space: leaf.space.to_string(),
                        block_path: Arc::clone(leaf.block_path),
                        bbox,
                        text: None,
                        points: pts,
                        length: 0.0,
                        area: 0.0,
                        closed: false,
                        height: 0.0,
                        rotation_deg: 0.0,
                        ..Default::default()
                    },
                    leaf.clips,
                );
                return Some(bbox);
            }
        }
        None
    }
}

#[derive(Default)]
struct ProxyEmitResult {
    bbox: Option<[f64; 4]>,
    emitted_strokes: bool,
    emitted_texts: bool,
}

#[inline]
fn merge_bbox_opt(acc: Option<[f64; 4]>, b: Option<[f64; 4]>) -> Option<[f64; 4]> {
    match (acc, b) {
        (Some(a), Some(c)) => Some([
            a[0].min(c[0]),
            a[1].min(c[1]),
            a[2].max(c[2]),
            a[3].max(c[3]),
        ]),
        (Some(a), None) => Some(a),
        (None, c) => c,
    }
}

fn custom_span_bbox_and_anchors(
    txt: &str,
    anchor: [f64; 2],
    h: f64,
    rot_rad: f64,
    align: (f32, f32),
) -> ([f64; 4], Vec<[f64; 2]>) {
    let lines: Vec<&str> = txt.split('\n').collect();
    let line_step = h * 1.5;
    let h_eff = h.max(1e-12);
    let w = lines
        .iter()
        .map(|line| cad_kernel::estimate_cad_text_width(line, h_eff, 0.85))
        .fold(0.0_f64, f64::max)
        .max(h * 0.5);
    let last_line_idx = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, _)| i)
        .max()
        .unwrap_or(0);
    let total_h = h_eff + last_line_idx as f64 * line_step;
    let (ax, ay) = (f64::from(align.0), f64::from(align.1));
    let lx0 = -ax * w;
    let lx1 = (1.0 - ax) * w;
    let (ly0, ly1) = if last_line_idx > 0 && align.1 == 0.0 {
        (-(last_line_idx as f64 * line_step), h_eff)
    } else {
        (-ay * total_h, (1.0 - ay) * total_h)
    };
    let (cr, sr) = (rot_rad.cos(), rot_rad.sin());
    let [wx, wy] = anchor;
    let corners = [
        [wx + lx0 * cr - ly0 * sr, wy + lx0 * sr + ly0 * cr],
        [wx + lx1 * cr - ly0 * sr, wy + lx1 * sr + ly0 * cr],
        [wx + lx1 * cr - ly1 * sr, wy + lx1 * sr + ly1 * cr],
        [wx + lx0 * cr - ly1 * sr, wy + lx0 * sr + ly1 * cr],
    ];
    let bbox = bbox_from_points(&corners).unwrap_or([wx, wy, wx + w, wy + h_eff]);
    let anchors: Vec<[f64; 2]> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, _)| [wx, wy - i as f64 * line_step])
        .collect();
    let anchors = if anchors.is_empty() {
        vec![anchor]
    } else {
        anchors
    };
    (bbox, anchors)
}

fn fallback_decoded_renderable(
    dec: &crate::protocol::DecodedCustomEntity,
    doc_dim_scale: f64,
    leaf: &LeafVisitCtx<'_>,
    is_paper: bool,
) -> crate::protocol::DecodedCustomRenderable {
    let mut out = crate::protocol::DecodedCustomRenderable::default();
    let scale_est = leaf.mat.scale_est().max(1e-9);
    if matches!(dec.kind, crate::protocol::CustomEntityKind::Text) {
        if let (Some(center), Some(txt), Some(base_h)) = (
            dec.center,
            dec.label.clone().filter(|s| !s.trim().is_empty()),
            dec.height.filter(|v| v.is_finite() && *v > 0.0),
        ) {
            let applied = dec.object_scale.filter(|s| s.is_finite() && *s > 0.0);
            let h = if is_paper
                && !leaf.block_path.is_empty()
                && dec.object_scale_source.as_deref() == Some("default_scale")
            {
                applied
                    .filter(|&s| s > 1.0)
                    .map_or(base_h, |s| base_h / s)
            } else if is_paper
                && leaf.block_path.is_empty()
                && dec.object_scale_source.as_deref() == Some("dim_scale")
            {
                applied.map_or(base_h, |s| (base_h / s) / scale_est)
            } else {
                base_h
            };
            out.texts.push(crate::protocol::CustomTextSpan {
                text: txt,
                anchor: center,
                height: h,
                rotation_rad: dec.rotation_deg.unwrap_or(0.0).to_radians(),
                align_x: 0.0,
                align_y: 0.0,
                wrap_width: None,
                box_height: None,
                line_step: None,
                width_factor: None,
            });
        }
        if dec.points.len() >= 2 {
            out.strokes.push(crate::protocol::CustomStroke {
                points: dec.points.clone(),
                closed: false,
                width_mul: 1.0,
                constant_width_world: 0.0,
                force_solid: false,
            });
        }
        return out;
    }
    if let Some(chain) = dec.dimension_chain() {
        if chain.dimline.len() >= 2 {
            out.strokes.push(crate::protocol::CustomStroke {
                points: chain.dimline.clone(),
                closed: false,
                width_mul: 1.0,
                constant_width_world: 0.0,
                force_solid: false,
            });
        }
        if !chain.degraded {
            for (&m, &d) in chain.measured.iter().zip(chain.dimline.iter()) {
                out.strokes.push(crate::protocol::CustomStroke {
                    points: vec![m, d],
                    closed: false,
                    width_mul: 1.0,
                    constant_width_world: 0.0,
                    force_solid: false,
                });
            }
        }
        let label_h = match chain.label_height {
            Some(h) => h,
            None if is_paper && !leaf.clips.is_empty() => 3.0 / scale_est,
            None => 3.0 * doc_dim_scale.max(1.0),
        };
        let dir = crate::protocol::upright_rotation_rad(dec.direction_rad.unwrap_or(0.0));
        for (mid, content) in chain.labels {
            out.texts.push(crate::protocol::CustomTextSpan {
                text: content,
                anchor: mid,
                height: label_h,
                rotation_rad: dir,
                align_x: 0.5,
                align_y: -0.2,
                wrap_width: None,
                box_height: None,
                line_step: None,
                width_factor: None,
            });
        }
        return out;
    }
    if !dec.detail_polylines.is_empty() {
        for poly in &dec.detail_polylines {
            if poly.points.len() >= 2 {
                out.strokes.push(crate::protocol::CustomStroke {
                    points: poly.points.clone(),
                    closed: poly.closed,
                    width_mul: 1.0,
                    constant_width_world: 0.0,
                    force_solid: false,
                });
            }
        }
    } else if let Some(shape) = dec.outline() {
        if shape.points.len() >= 2 {
            out.strokes.push(crate::protocol::CustomStroke {
                points: shape.points,
                closed: shape.closed,
                width_mul: shape.width_mul,
                constant_width_world: 0.0,
                force_solid: false,
            });
        }
    }
    out.texts.extend(dec.extra_texts.iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        CustomEntityKind, CustomStroke, CustomTextSpan, DecodedCustomEntity,
        DecodedCustomRenderable,
    };

    #[test]
    fn shape_placeholder_bounds_match_the_scene_for_tilted_and_tiny_shapes() {
        use acadrust::{entities::Shape, Vector3};

        // With an oblique XY basis the square enclosing the diamond projects wider.
        for (normal, size, elevation) in [
            (Vector3::new(1., 1., 1.), 10., 3.),
            (Vector3::new(0., 0., 1.), 0.000002, 0.),
            (Vector3::new(0., 0., -1.), 0., 0.),
        ] {
            let mut doc = CadDocument::new();
            let mut shape = Shape::new();
            shape.size = size;
            shape.insertion_point = Vector3::new(0., 0., elevation);
            shape.normal = normal;
            let entity = EntityType::Shape(Box::new(shape));
            let bounds = crate::geometry_core::entity_raw_bbox_2d(&entity).expect("bounds");
            doc.add_entity(entity).expect("shape");
            let scene = build_normalized_scene(&doc, "Model", &[]).expect("scene");
            let row = scene.entities.iter().find(|e| e.etype == "SHAPE").expect("shape");
            let r = (size * 0.5).max(1e-12);
            let vertices = [(0., -r), (r, 0.), (0., r), (-r, 0.)].map(|(x, y)| {
                let (x, y) = Mat4::IDENTITY.apply_ocs_xy(normal, x, y, elevation);
                [x, y]
            });
            assert_eq!(row.points, vertices);
            assert_eq!(row.bbox, cad_kernel::geom2d::bbox_from_points(&vertices).unwrap());
            assert_eq!(<[f64; 4]>::from(bounds), row.bbox, "normal={normal:?} size={size}");
        }
    }

    #[test]
    fn shape_placeholder_keeps_elevation_until_the_insert_is_projected() {
        use crate::geometry_core::{leaf_entity_bbox_mat4, TextSource};
        use acadrust::{entities::{Insert, Shape}, tables::BlockRecord, Vector3};

        let mut doc = CadDocument::new();
        let mut block = BlockRecord::new("PART");
        block.handle = doc.allocate_handle();
        let mut shape = Shape::new();
        shape.common.owner_handle = block.handle;
        shape.size = 8.;
        shape.insertion_point = Vector3::new(0., 0., 5.);
        shape.normal = Vector3::new(0., 0., 1.);
        doc.block_records.add(block).expect("block");
        let entity = EntityType::Shape(Box::new(shape));
        let ins = Insert::new("PART", Vector3::ZERO)
            .with_normal(Vector3::new(1., 0., 0.))
            .with_rotation(std::f64::consts::FRAC_PI_4)
            .with_scale(2., 3., 4.);
        let world = Mat4::from_insert_cell(&ins, Vector3::ZERO, 0, 0, None);
        let decode = crate::decode_ctx::DocDecodeCtx::default_western();
        let source = TextSource { doc: &doc, decode: &decode };
        let bounds = leaf_entity_bbox_mat4(&entity, &world, false, source).expect("leaf bounds");
        doc.add_entity(entity).expect("shape");
        let mut budget = 1;
        let exact = crate::geometry_core::exact_insert_bbox_mat4_with_clips(
            &doc, &ins, &Mat4::IDENTITY, None, None, &[], &mut Vec::new(), &mut budget, 0, false, None,
        );
        assert!(matches!(exact, crate::geometry_core::ExactInsertBbox::Computed(Some(b)) if b == bounds));
        assert_eq!(budget, 0);
        doc.add_entity(EntityType::Insert(Box::new(ins))).expect("insert");
        let scene = build_normalized_scene(&doc, "Model", &[]).expect("scene");
        let row = scene.entities.iter().find(|e| e.etype == "SHAPE").expect("shape");
        // The insert maps local Z to world X and scales the elevation by four.
        assert_eq!([row.bbox[0], row.bbox[2]], [20., 20.]);
        assert_eq!(<[f64; 4]>::from(bounds), row.bbox);
    }

    fn make_decoded(dxf_class: &str, kind: CustomEntityKind, label: Option<&str>) -> DecodedCustomEntity {
        DecodedCustomEntity {
            handle: "1A".to_string(),
            dxf_class: dxf_class.to_string(),
            kind,
            layer: "0".to_string(),
            has_proxy_graphics: false,
            decoded_from: "test",
            experimental_heuristic: false,
            start: None,
            end: None,
            center: None,
            width: None,
            height: None,
            thickness: None,
            rotation_deg: None,
            label: label.map(str::to_string),
            properties: Default::default(),
            text_items: Vec::new(),
            points: Vec::new(),
            direction_rad: None,
            dimline_offset: None,
            measurements: Vec::new(),
            measurement_labels: Vec::new(),
            object_scale: None,
            object_scale_source: None,
            dimline_offset_unavailable_reason: None,
            detail_polylines: Vec::new(),
            extra_texts: Vec::new(),
            dimension_run_unavailable_reason: None,
        }
    }

    fn make_leaf(block_path: &Arc<[String]>) -> LeafVisitCtx<'_> {
        LeafVisitCtx {
            world: Mat4::IDENTITY,
            mat: SceneMat2D::identity(),
            layer: "0".to_string(),
            space: "Model",
            block_path,
            clips: &[],
            handle: 0x1A,
            handle_hex: "1A".to_string(),
            etype: "ACAD_PROXY_ENTITY".to_string(),
        }
    }

    fn run_emit(
        dec: &DecodedCustomEntity,
        renderable: DecodedCustomRenderable,
        skip: (bool, bool),
    ) -> (Option<[f64; 4]>, Vec<SceneEntity>) {
        run_emit_in(dec, renderable, skip, SceneMat2D::identity())
    }

    fn run_emit_in(
        dec: &DecodedCustomEntity,
        renderable: DecodedCustomRenderable,
        skip: (bool, bool),
        mat: SceneMat2D,
    ) -> (Option<[f64; 4]>, Vec<SceneEntity>) {
        with_ctx("Model", true, |ctx| {
            let block_path: Arc<[String]> = Arc::default();
            let leaf = LeafVisitCtx { mat, ..make_leaf(&block_path) };
            let bbox = ctx.emit_decoded_renderable(dec, renderable, &leaf, skip);
            (bbox, std::mem::take(&mut ctx.entities))
        })
    }

    /// Builds a minimal `BuildCtx` whose native space is `native_space`; `native_is_model`
    /// mirrors whether that space resolved to the `*Model_Space` block record.
    fn with_ctx<R>(
        native_space: &str,
        native_is_model: bool,
        f: impl FnOnce(&mut BuildCtx<'_>) -> R,
    ) -> R {
        let doc = CadDocument::new();
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::default_western();
        let layer_states = crate::build_layer_states(&doc);
        let layers = LayerTable::from_layer_states(&layer_states);
        let xclip = build_xclip_index(&doc);
        let sort_index = cad_kernel::SortOrderIndex::build(&doc);
        let style_fonts = HashMap::new();
        let xrefs = HashMap::new();
        let mut surfaces = crate::explode::SurfaceCache::new();
        let mut definitions = spatial::Definitions::default();
        let mut model_clips = BTreeMap::new();
        let mut xref_issues = Vec::new();
        let mut ctx = BuildCtx {
            window: None,
            native_space: NativeSpace { name: native_space, is_model: native_is_model },
            doc: &doc,
            placements: Default::default(),
            definitions: &mut definitions,
            source_document_id: 0,
            surfaces: &mut surfaces,
            decode_ctx,
            layers: &layers,
            layer_states: &layer_states,
            linetype_intern: HashMap::new(),
            parent_nonplot: false,
            current_entity_color: (7, None),
            current_entity_lineweight_mm: None,
            current_entity_linetype: None,
            current_entity_inherited_parent_layer: false,
            xclip: &xclip,
            model_clips: &mut model_clips,
            sort_index: &sort_index,
            style_fonts: &style_fonts,
            xrefs: &xrefs,
            xref_failures: None,
            xref_issues: &mut xref_issues,
            proxy_banners: ProxyBannerRegistry::from_doc(&doc),
            anno_active_scale_name: String::new(),
            entities: Vec::new(),
            block_instances: Vec::new(),
            ole_frames: Vec::new(),
            insert_handle_stack: Arc::default(),
            truncated: false,
            depth_truncated_count: 0,
            cycle_refs_count: 0,
            unresolved_blocks: Default::default(),
            invalid_entities_skipped: 0,
            invalid_coords_skipped: 0,
            hidden_layer_entity_count: 0,
            hidden_by_layer: BTreeMap::new(),
            missing_xrefs_count: 0,
            missing_xref_blocks: Vec::new(),
            spline_errors: Default::default(),
            projection_errors: Default::default(),
            layout_status: Ok(()),
            dim_samples: Vec::new(),
            hatch_overlay: None,
        };
        f(&mut ctx)
    }

    #[test]
    fn decoded_pipevalve_lands_in_scene_entities_with_all_stroke_points() {
        let dec = make_decoded("TCH_PIPEVALVE", CustomEntityKind::PipeFitting, None);
        let renderable = DecodedCustomRenderable {
            strokes: vec![
                CustomStroke {
                    points: vec![[0.0, 0.0], [100.0, 50.0]],
                    closed: false,
                    width_mul: 1.0,
                    constant_width_world: 0.0,
                    force_solid: false,
                },
                CustomStroke {
                    points: vec![[100.0, 0.0], [0.0, 50.0]],
                    closed: false,
                    width_mul: 1.0,
                    constant_width_world: 0.0,
                    force_solid: false,
                },
            ],
            texts: Vec::new(),
        };
        let (bbox, ents) = run_emit(&dec, renderable, (false, false));
        assert_eq!(bbox, Some([0.0, 0.0, 100.0, 50.0]));
        assert_eq!(ents.len(), 1);
        assert_eq!(ents[0].etype, "TCH_PIPEVALVE");
        assert_eq!(ents[0].representation, Representation::DecodedProxy);
        assert_eq!(ents[0].points.len(), 4);
        assert!(ents[0].length > 200.0);
    }

    #[test]
    fn decoded_elevation_label_lands_in_any_text_without_duplicate_proxy_text() {
        let dec = make_decoded("TCH_ELEVATION", CustomEntityKind::Elevation, Some("±0.000"));
        let make_renderable = || DecodedCustomRenderable {
            strokes: vec![CustomStroke {
                points: vec![[0.0, 0.0], [150.0, 150.0], [-150.0, 150.0]],
                closed: true,
                width_mul: 1.0,
                constant_width_world: 0.0,
                force_solid: false,
            }],
            texts: vec![CustomTextSpan {
                text: "±0.000".to_string(),
                anchor: [180.0, 180.0],
                height: 300.0,
                rotation_rad: 0.0,
                align_x: 0.0,
                align_y: 0.0,
                wrap_width: None,
                box_height: None,
                line_step: None,
                width_factor: None,
            }],
        };

        let (_, ents) = run_emit(&dec, make_renderable(), (false, false));
        assert_eq!(ents.len(), 2);
        let geom = ents
            .iter()
            .find(|e| e.representation == Representation::DecodedProxy)
            .expect("geometry row");
        assert_eq!(geom.etype, "TCH_ELEVATION");
        assert!(geom.text.is_none());
        let txt = ents
            .iter()
            .find(|e| e.representation == Representation::TextAnchor)
            .expect("text row");
        assert!(txt.custom_decoded_text);
        assert_eq!(txt.etype, "TCH_ELEVATION");
        assert_eq!(txt.text.as_deref(), Some("±0.000"));

        // Partial proxy already emitted strokes: decoded text still emits, geometry is skipped.
        let (_, partial_ents) = run_emit(&dec, make_renderable(), (true, false));
        assert_eq!(partial_ents.len(), 1);
        assert_eq!(partial_ents[0].representation, Representation::TextAnchor);
        assert!(partial_ents[0].custom_decoded_text);
        assert_eq!(partial_ents[0].text.as_deref(), Some("±0.000"));
    }

    fn span_at(text: &str, y: f64, rotation_rad: f64) -> CustomTextSpan {
        CustomTextSpan {
            text: text.to_string(),
            anchor: [0.0, y],
            height: 10.0,
            rotation_rad,
            align_x: 0.0,
            align_y: 0.0,
            wrap_width: None,
            box_height: None,
            line_step: None,
            width_factor: None,
        }
    }

    /// Decoded spans carry the same frame orientation as native text, so a reflecting parent
    /// is visible to consumers that stack rows across the baseline (#1809).
    #[test]
    fn decoded_text_spans_record_a_reflected_frame() {
        let reflect_x = SceneMat2D::from_array([-1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        let reflect_y = SceneMat2D::from_array([1.0, 0.0, 0.0, -1.0, 0.0, 0.0]);
        let rotate_pi = SceneMat2D::from_array([-1.0, 0.0, 0.0, -1.0, 0.0, 0.0]);
        // Survey-scale placements: a far origin and a large uniform scale, so the height check
        // below runs at drawing magnitudes and not only at unit scale.
        let far_reflect_x = SceneMat2D::from_array([-250.0, 0.0, 0.0, 250.0, 4.0e6, -2.5e6]);
        let far_rotate_pi = SceneMat2D::from_array([-250.0, 0.0, 0.0, -250.0, 4.0e6, -2.5e6]);
        let dec = make_decoded("TCH_MULTILEADER", CustomEntityKind::Text, None);
        for (mat, scale, rot, mirrored) in [
            (SceneMat2D::identity(), 1.0, 0.0, false),
            (SceneMat2D::identity(), 1.0, 0.6, false),
            (reflect_x, 1.0, 0.0, true),
            (reflect_y, 1.0, 0.6, true),
            (rotate_pi, 1.0, 0.6, false),
            (far_reflect_x, 250.0, 0.6, true),
            (far_rotate_pi, 250.0, 0.6, false),
        ] {
            let renderable = DecodedCustomRenderable {
                strokes: Vec::new(),
                texts: vec![span_at("KL4(3) 250×400", 15.0, rot), span_at("4Φ22", 0.0, rot)],
            };
            let (_, ents) = run_emit_in(&dec, renderable, (false, false), mat);
            assert_eq!(ents.len(), 2);
            let expected = 10.0 * scale;
            for row in &ents {
                assert!(row.custom_decoded_text);
                assert_eq!(row.text_frame_mirrored, mirrored, "{mat:?} rot={rot}");
                // The reported height stays unsigned and carries the placement scale; the
                // tolerance is relative so it does not loosen or tighten with magnitude.
                let err = (row.height - expected).abs();
                assert!(err <= 1e-9 * expected, "{mat:?}: {}", row.height);
            }
        }
    }

    /// An upright dimension label reports the reversed baseline, so a reflection that turned
    /// the label around leaves the reported frame unmirrored, and an unreflected turn mirrors it.
    #[test]
    fn upright_dimension_spans_fold_the_turn_into_the_frame() {
        let reflect_x = SceneMat2D::from_array([-1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        let far_reflect_x = SceneMat2D::from_array([-250.0, 0.0, 0.0, 250.0, 4.0e6, -2.5e6]);
        let far_scale = SceneMat2D::from_array([250.0, 0.0, 0.0, 250.0, 4.0e6, -2.5e6]);
        let dec = make_decoded("TCH_DIMENSION2", CustomEntityKind::Dimension, None);
        for (mat, scale, rot, mirrored) in [
            (SceneMat2D::identity(), 1.0, 0.0, false),
            // Baseline points at 180 degrees; upright turns it to 0 with up on its right.
            (SceneMat2D::identity(), 1.0, std::f64::consts::PI, true),
            // The reflection sends the baseline to 180 degrees with up on the left of -X.
            (reflect_x, 1.0, 0.0, false),
            // The same cases at survey scale: the turn and the reflection do not depend on
            // the placement's magnitude or origin.
            (far_scale, 250.0, std::f64::consts::PI, true),
            (far_reflect_x, 250.0, 0.0, false),
        ] {
            let renderable = DecodedCustomRenderable {
                strokes: Vec::new(),
                texts: vec![span_at("3600", 0.0, rot)],
            };
            let (_, ents) = run_emit_in(&dec, renderable, (false, false), mat);
            let row = ents
                .iter()
                .find(|e| e.representation == Representation::TextAnchor)
                .expect("text row");
            assert_eq!(row.text_frame_mirrored, mirrored, "{mat:?} rot={rot}");
            // An angle does not scale with coordinates, so an absolute bound is the right one.
            assert!(row.rotation_deg.abs() < 1e-9, "{}", row.rotation_deg);
            let expected = 10.0 * scale;
            assert!((row.height - expected).abs() <= 1e-9 * expected, "{mat:?}: {}", row.height);
        }
    }

    /// Proxy texts follow the placement frame: a reflecting parent mirrors them, a half-turn
    /// does not, so rebar stacks read from proxy graphics agree with native text.
    #[test]
    fn proxy_texts_record_a_reflected_placement_frame() {
        let pf = crate::fidelity_ext::ProxyFallback {
            class_name: "CUSTOM_NOTE".into(),
            polylines: Vec::new(),
            texts: vec![(0., 15., 10., "KL4(3) 250×400".into()), (0., 0., 10., "4Φ22".into())],
            bounds: Some(((0., 0.), (80., 25.))),
            is_placeholder: false,
            placeholder_label: None,
        };
        for (mat, mirrored) in [
            (SceneMat2D::identity(), false),
            (SceneMat2D::from_array([-1.0, 0.0, 0.0, 1.0, 0.0, 0.0]), true),
            (SceneMat2D::from_array([1.0, 0.0, 0.0, -1.0, 0.0, 0.0]), true),
            (SceneMat2D::from_array([-1.0, 0.0, 0.0, -1.0, 0.0, 0.0]), false),
            (SceneMat2D::from_array([0.0, 2.0, 2.0, 0.0, 5.0, 5.0]), true),
        ] {
            let rows = with_ctx("Model", true, |ctx| {
                let block_path: Arc<[String]> = Arc::default();
                let leaf = LeafVisitCtx { mat, ..make_leaf(&block_path) };
                let res = ctx.visit_proxy_real_graphics(&pf, &leaf);
                assert!(res.emitted_texts);
                std::mem::take(&mut ctx.entities)
            });
            let texts: Vec<_> =
                rows.iter().filter(|e| e.representation == Representation::ProxyText).collect();
            assert_eq!(texts.len(), 2, "{mat:?}");
            for row in texts {
                assert_eq!(row.text_frame_mirrored, mirrored, "{mat:?}");
                assert!(row.height > 0.0, "{}", row.height);
            }
        }
    }

    /// A row that reports a fixed baseline is judged against it, not by the placement's
    /// determinant: at 0 degrees `sx=-1` keeps local +Y up and a half-turn turns it down.
    #[test]
    fn fixed_baseline_rows_judge_the_frame_against_the_reported_baseline() {
        use std::f64::consts::{FRAC_PI_2, PI};
        for (arr, rot, mirrored) in [
            ([1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 0.0, false),
            ([-1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 0.0, false),
            ([1.0, 0.0, 0.0, -1.0, 0.0, 0.0], 0.0, true),
            ([-1.0, 0.0, 0.0, -1.0, 0.0, 0.0], 0.0, true),
            // Survey-scale placement: magnitude and origin do not change the side.
            ([-250.0, 0.0, 0.0, -250.0, 4.0e6, -2.5e6], 0.0, true),
            ([250.0, 0.0, 0.0, -250.0, 4.0e6, -2.5e6], 0.0, true),
            // A reported baseline that is the projected one agrees with the determinant.
            ([-1.0, 0.0, 0.0, 1.0, 0.0, 0.0], PI, true),
            ([0.0, -1.0, 1.0, 0.0, 0.0, 0.0], FRAC_PI_2, false),
            // Collapsed or nonfinite placements carry no frame.
            ([0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 0.0, false),
            ([f64::NAN, 0.0, 0.0, 1.0, 0.0, 0.0], 0.0, false),
        ] {
            let mat = SceneMat2D::from_array(arr);
            assert_eq!(reported_baseline_frame_mirrored(&mat, rot), mirrored, "{arr:?} rot={rot}");
        }
    }

    /// TianZheng text whose height came from $DIMSCALE: model space keeps the drawing-unit
    /// height, paper space divides it back to plotted millimetres.
    fn dim_scaled_text() -> DecodedCustomEntity {
        let mut dec = make_decoded("TCH_TEXT", CustomEntityKind::Text, Some("A-01"));
        dec.center = Some([10.0, 20.0]);
        dec.height = Some(350.0);
        dec.object_scale = Some(100.0);
        dec.object_scale_source = Some("dim_scale".to_string());
        dec
    }

    fn fallback_height(native_space: &str, native_is_model: bool, leaf_space: &str) -> f64 {
        let dec = dim_scaled_text();
        with_ctx(native_space, native_is_model, |ctx| {
            let block_path: Arc<[String]> = Arc::default();
            let leaf = LeafVisitCtx { space: leaf_space, ..make_leaf(&block_path) };
            let is_paper = !ctx.leaf_in_model_space(&leaf);
            let out = fallback_decoded_renderable(&dec, 100.0, &leaf, is_paper);
            assert_eq!(out.texts.len(), 1);
            out.texts[0].height
        })
    }

    #[test]
    fn custom_entity_space_follows_model_block_record_not_tab_label() {
        // Localized model tabs (zh-CN, es, de) and the canonical label all keep model heights.
        for name in ["Model", "MODEL", "模型", "Modelo", "Modell"] {
            assert_eq!(fallback_height(name, true, name), 350.0, "model tab {name}");
        }
        // A paper tab that a writer labelled "Model" is still paper space.
        assert_eq!(fallback_height("Model", false, "Model"), 3.5);
        assert_eq!(fallback_height("model", false, "model"), 3.5);
        // Viewport-projected model geometry inside a paper build stays on the paper path,
        // even when the paper tab itself is called "Model".
        assert_eq!(fallback_height("Layout1", false, "Layout1:VP2"), 3.5);
        assert_eq!(fallback_height("Model", false, "Model:VP2"), 3.5);
        // A leaf outside the native model space never inherits model identity by label.
        assert_eq!(fallback_height("模型", true, "Model"), 3.5);
        assert_eq!(fallback_height("模型", true, "模型:VP2"), 3.5);
    }

    #[test]
    fn shape_in_scaled_insert_applies_scale_once() {
        use acadrust::entities::{Insert, Shape};
        use acadrust::tables::BlockRecord;
        use acadrust::Vector3;

        // This pins the SHAPE anchor placeholder: the diamond of half-size `size / 2` in the
        // SHAPE's OCS. Today `visit_shape` never resolves SHX glyphs at all, so EVERY SHAPE is
        // drawn as this placeholder regardless of its style; the fixture is NOT what selects the
        // placeholder now. The SHAPE below additionally names no style and the document has no
        // shape-file (or unnamed) style a nameless SHAPE could fall back to, so its glyph stays
        // unresolvable and the expectations remain the placeholder even after SHAPE bounds
        // follow the real strokes of a resolved glyph (#1096); the precondition assert below
        // only guards that future-proofing, not the current behaviour. Every factor here
        // (unit/axis-aligned OCS basis, integer scales, half-size 5) is exact in binary floating
        // point, so the anchor diamond and its bbox are compared bit-exactly.
        for (normal, scale, expected_bbox, expected_pts) in [
            (
                Vector3::new(0.0, 0.0, 1.0),
                3.0,
                [15.0, 45.0, 45.0, 75.0],
                vec![[30.0, 45.0], [45.0, 60.0], [30.0, 75.0], [15.0, 60.0]],
            ),
            (
                Vector3::new(0.0, 0.0, -1.0),
                2.0,
                [-30.0, 30.0, -10.0, 50.0],
                vec![[-20.0, 30.0], [-30.0, 40.0], [-20.0, 50.0], [-10.0, 40.0]],
            ),
        ] {
            let mut doc = CadDocument::new();
            let mut block = BlockRecord::new("SHP_BLK");
            block.handle = doc.allocate_handle();
            let mut shp = Shape::new();
            shp.common.owner_handle = block.handle;
            shp.insertion_point = Vector3::new(10.0, 20.0, 0.0);
            shp.size = 10.0;
            shp.normal = normal;
            shp.style_name = Default::default();
            shp.style_handle = None;
            doc.block_records.add(block).unwrap();
            assert!(
                !doc.text_styles.iter().any(|s| s.is_shape_file || s.name.is_empty()),
                "fixture must leave the SHAPE glyph unresolvable so it exercises the placeholder"
            );
            doc.add_entity(EntityType::Shape(Box::new(shp))).unwrap();

            let mut ins = Insert::new("SHP_BLK", Vector3::new(0.0, 0.0, 0.0));
            ins.set_x_scale(scale);
            ins.set_y_scale(scale);
            ins.set_z_scale(scale);
            doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

            let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
            let row = scene.entities.iter().find(|e| e.etype == "SHAPE").unwrap();
            assert_eq!(row.bbox, expected_bbox, "normal={normal:?} scale={scale}: SHAPE bbox");
            assert_eq!(
                row.points, expected_pts,
                "normal={normal:?} scale={scale}: SHAPE anchor diamond"
            );
        }
    }
}

#[cfg(test)]
mod helix_tests {
    use crate::scene_ir::build_normalized_scene;
    use acadrust::{entities::Helix, CadDocument, EntityType, Vector3};
    use std::f64::consts::TAU;

    #[test]
    fn helix_fallback_preserves_sweep_and_limits_only_the_samples() {
        for (turns, right) in [(0.1, true), (64., true), (100.25, false), (512., true)] {
            let mut doc = CadDocument::new();
            let mut helix = Helix::new();
            helix.start_point = Vector3::new(10., 0., 0.);
            helix.radius = 10.;
            helix.turns = turns;
            helix.handedness = right;
            doc.add_entity(EntityType::Helix(Box::new(helix))).unwrap();
            let scene = build_normalized_scene(&doc, "Model", &[]).unwrap();
            let row = scene.entities.iter().find(|e| e.etype == "HELIX").unwrap();
            let angle = if right { TAU * turns } else { -TAU * turns };
            assert!((row.length - 10. * angle.abs()).abs() < 1e-8, "{turns}: {}", row.length);
            assert!(row.points.len() <= 513);
            let last = row.points.last().unwrap();
            assert!((last[0] - 10. * angle.cos()).abs() < 1e-8);
            assert!((last[1] - 10. * angle.sin()).abs() < 1e-8);
            let areas = scene.closed_loops_all();
            let limited = turns >= 64.;
            assert_eq!(areas.degraded_reasons.iter().any(|r| r == "helix_sampling_budget(1)"), limited);
            if limited {
                assert_ne!(areas.area_certainty, crate::scene_ir::AreaCertainty::Exact);
                assert_eq!(row.bbox, [-10., -10., 10., 10.]);
            }
        }
    }
}
