//! Software Z-buffer shaded 3D solid rasterizer backed by upstream `acadrust::render::compile`
//! (`SolidStyle::ShadedWithEdges`). Zero hand-rolled ACIS tessellation: we consume `Scene.fills`
//! (with smooth normals) and `Scene.strokes` (occluded crease/edge lines) directly from `acadrust`,
//! then composite underneath 2D annotations/leaders/dimensions.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use acadrust::entities::Insert;
use acadrust::objects::ObjectType;
use acadrust::render::{
    compile, CompileOptions, DisplaySpace, DrawPath, Fill, SolidStyle, StandardVisualStyle, Stroke,
    VisualStyleRequest,
};
use acadrust::types::{Handle, Vector3};
use acadrust::{CadDocument, EntityType};
use cad_kernel::transform::Mat4;
use cad_scene_ir::scene_ir::{build_xclip_index, ActiveClip, XClipIndex};
use tiny_skia::Pixmap;

use crate::render::{PixelProjector, ThemeMode, Viewport};

fn is_visible_plottable_entity(doc: &CadDocument, e: &EntityType) -> bool {
    if e.common().invisible {
        return false;
    }
    let layer_name = &e.common().layer;
    !cad_kernel::is_never_plotted_layer(layer_name)
        && doc
            .layers
            .get(layer_name)
            .is_none_or(|l| l.is_plottable && !l.flags.frozen && !l.flags.off)
}

fn is_3d_solid_entity(e: &EntityType) -> bool {
    matches!(
        e,
        EntityType::Solid3D(_) | EntityType::Surface(_) | EntityType::Body(_)
    )
}

/// Collect lowercase block record names that directly or transitively contain at least one
/// visible, plottable 3D ACIS solid/surface/body.
fn collect_3d_bearing_blocks(doc: &CadDocument) -> HashSet<String> {
    let mut blocks_with_3d = HashSet::new();
    for br in doc.block_records.iter() {
        let has_direct = br.entity_handles.iter().any(|h| {
            doc.get_entity(*h)
                .is_some_and(|e| is_3d_solid_entity(e) && is_visible_plottable_entity(doc, e))
        });
        if has_direct {
            blocks_with_3d.insert(br.name.to_ascii_lowercase());
        }
    }
    if blocks_with_3d.is_empty() {
        return blocks_with_3d;
    }
    for _ in 0..cad_kernel::MAX_BLOCK_DEPTH {
        let mut grew = false;
        for br in doc.block_records.iter() {
            let b_low = br.name.to_ascii_lowercase();
            if blocks_with_3d.contains(&b_low) {
                continue;
            }
            let reaches_3d = br.entity_handles.iter().any(|h| {
                doc.get_entity(*h).is_some_and(|e| {
                    is_visible_plottable_entity(doc, e)
                        && cad_kernel::as_insert(e).is_some_and(|ins| {
                            blocks_with_3d.contains(&ins.block_name.to_ascii_lowercase())
                        })
                })
            });
            if reaches_3d {
                blocks_with_3d.insert(b_low);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    blocks_with_3d
}

/// Fast pre-check returning `true` when any visible, plottable 3D ACIS solid/surface/body
/// exists in `*Model_Space` (or any non-layout block definition).
#[allow(dead_code)]
pub(crate) fn doc_has_3d_solids(doc: &CadDocument) -> bool {
    !collect_3d_bearing_blocks(doc).is_empty()
}

/// Build a shallow-cloned `CadDocument` (`Arc<EntityType>` refcount copy) retaining ONLY
/// 3D ACIS solids, ancestor `INSERT` chains leading to 3D solids, and PaperSpace `VIEWPORT` /
/// `ViewBorder` entities so `acadrust::render::compile` never spends seconds tessellating
/// tens of thousands of 2D lines/hatches/texts that the 3D Z-buffer discards.
fn prune_doc_for_3d_solids(doc: &CadDocument) -> Option<CadDocument> {
    let blocks_with_3d = collect_3d_bearing_blocks(doc);
    if blocks_with_3d.is_empty() {
        return None;
    }
    let any_root = blocks_with_3d.contains("*model_space")
        || blocks_with_3d.iter().any(|b| b.starts_with("*paper_space"));
    if !any_root {
        return None;
    }
    let mut pruned = doc.clone();
    for br in pruned.block_records.iter_mut() {
        let is_paper = br.name.starts_with("*Paper_Space");
        if !is_paper && !blocks_with_3d.contains(&br.name.to_ascii_lowercase()) {
            br.entity_handles.clear();
            continue;
        }
        br.entity_handles.retain(|h| {
            let Some(e) = doc.get_entity(*h) else {
                return false;
            };
            if is_3d_solid_entity(e) {
                return true;
            }
            if is_paper && matches!(e, EntityType::Viewport(_) | EntityType::ViewBorder(_)) {
                return true;
            }
            cad_kernel::as_insert(e)
                .is_some_and(|ins| blocks_with_3d.contains(&ins.block_name.to_ascii_lowercase()))
        });
    }
    Some(pruned)
}

/// Upper bound on world placements enumerated for one insert path (`MINSERT` cells multiply
/// along nested inserts); placements past it get no hole.
const MAX_HOLE_PLACEMENTS: usize = 4096;

/// Inverted `XCLIP`s (`ACAD_XREC_ROUNDTRIP` 70=1, read by `cad-scene-ir`'s [`XClipIndex`]).
/// `acadrust::render::compile` only reads `SpatialFilter::boundary_points` and always keeps the
/// inside, so these filters are switched off in the pruned document and their boundaries are
/// cut back out of the raster as holes, matching `rich_ir`'s even-odd clip (#1760).
struct InvertedClips {
    index: XClipIndex,
    inserts: HashSet<Handle>,
}

/// The insert's `ACAD_FILTER` / `SPATIAL` object, found the same way `acadrust` finds it.
fn spatial_filter_handle(doc: &CadDocument, ins: &Insert) -> Option<Handle> {
    let entry = |handle: Handle, name: &str| match doc.objects.get(&handle)? {
        ObjectType::Dictionary(d) => d
            .entries
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, h)| *h),
        _ => None,
    };
    let filters = entry(ins.common.xdictionary_handle?, "ACAD_FILTER")?;
    let spatial = entry(filters, "SPATIAL")?;
    matches!(doc.objects.get(&spatial)?, ObjectType::SpatialFilter(_)).then_some(spatial)
}

/// Switch off every inverted clip the pruned walk would reach and remember its inserts.
fn detach_inverted_clips(pruned: &mut CadDocument) -> Option<InvertedClips> {
    let clipped: Vec<Handle> = pruned
        .block_records
        .iter()
        .flat_map(|br| br.entity_handles.iter().copied())
        .filter(|h| {
            pruned
                .get_entity(*h)
                .and_then(cad_kernel::as_insert)
                .is_some_and(|ins| ins.common.xdictionary_handle.is_some())
        })
        .collect();
    if clipped.is_empty() {
        return None;
    }
    let index = build_xclip_index(pruned);
    let mut inserts = HashSet::new();
    let mut filters = Vec::new();
    for h in clipped {
        let Some(ins) = pruned.get_entity(h).and_then(cad_kernel::as_insert) else {
            continue;
        };
        if !index.get(ins).is_some_and(|clip| clip.inverted) {
            continue;
        }
        if let Some(filter) = spatial_filter_handle(pruned, ins) {
            filters.push(filter);
            inserts.insert(h);
        }
    }
    for filter in filters {
        if let Some(ObjectType::SpatialFilter(sf)) = pruned.objects.get_mut(&filter) {
            sf.display_enabled = false;
        }
    }
    (!inserts.is_empty()).then_some(InvertedClips { index, inserts })
}

impl InvertedClips {
    /// WCS hole rings of every inverted clip on `path` (outermost insert first), one ring per
    /// `MINSERT` placement, placed like `rich_ir` does (block base point included).
    fn hole_rings(&self, doc: &CadDocument, path: &[Handle]) -> Vec<Vec<[f64; 2]>> {
        let mut rings = Vec::new();
        if !path.iter().any(|h| self.inserts.contains(h)) {
            return rings;
        }
        let mut parents = vec![Mat4::IDENTITY];
        for h in path {
            let Some(ins) = doc.get_entity(*h).and_then(cad_kernel::as_insert) else {
                return Vec::new();
            };
            let base = cad_kernel::block_base_point(doc, &ins.block_name);
            let (cells, _) = cad_kernel::expand_insert_cells_se3_capped(
                ins,
                base,
                None,
                cad_kernel::MAX_MINSERT_DIM,
                MAX_HOLE_PLACEMENTS,
            );
            let placed: Vec<Mat4> = parents
                .iter()
                .flat_map(|p| cells.iter().map(move |cell| p.mul(&cell.mat4)))
                .take(MAX_HOLE_PLACEMENTS)
                .collect();
            if self.inserts.contains(h) {
                if let Some(clip) = self.index.get(ins) {
                    rings.extend(
                        placed
                            .iter()
                            .map(|m| clip.placed(|x, y| m.apply_xyz_xy(x, y, 0.0))),
                    );
                }
            }
            parents = placed;
        }
        rings
    }
}

/// A hole ring projected to pixel space, with its pixel bounds for a cheap reject.
struct HolePx {
    ring: ActiveClip,
    bbox: [f64; 4],
}

fn holes_to_px(rings: Vec<Vec<[f64; 2]>>, vp: &Viewport) -> Vec<HolePx> {
    rings
        .into_iter()
        .filter(|ring| ring.len() >= 3)
        .map(|ring| {
            let px: Vec<[f64; 2]> = ring
                .iter()
                .map(|&[x, y]| {
                    let (u, v) = vp.to_px_f64(x, y);
                    [u, v]
                })
                .collect();
            let bbox = px.iter().fold(
                [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
                |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])],
            );
            HolePx { ring: ActiveClip::new(px, false), bbox }
        })
        .collect()
}

/// Whether the pixel-space point falls inside (or on) any hole.
#[inline]
fn in_hole(holes: &[HolePx], x: f64, y: f64) -> bool {
    holes.iter().any(|h| {
        x >= h.bbox[0] && x <= h.bbox[2] && y >= h.bbox[1] && y <= h.bbox[3] && h.ring.passes(x, y)
    })
}

/// Derive a screen-density-adaptive ACIS chord tolerance (`~0.75 px` in model units)
/// so 3D solids stay silhouette-smooth without oversampling sub-pixel micro-triangles.
fn adaptive_chord_tolerance(doc: &CadDocument, layout_name: &str, vp: &Viewport) -> f64 {
    let model_scale = if layout_name.is_empty() || layout_name.eq_ignore_ascii_case("Model") {
        1.0
    } else {
        let mut best_area = 0.0_f64;
        let mut best_scale = 1.0_f64;
        for br in doc.block_records.iter() {
            if !br.name.starts_with("*Paper_Space") {
                continue;
            }
            for h in &br.entity_handles {
                let Some(EntityType::Viewport(v)) = doc.get_entity(*h) else {
                    continue;
                };
                if v.id == 1 || v.view_height <= 1e-9 || v.height <= 1e-9 {
                    continue;
                }
                let area = v.width.abs() * v.height.abs();
                if area > best_area {
                    best_area = area;
                    best_scale = (v.height / v.view_height).abs().max(1e-9);
                }
            }
        }
        best_scale
    };
    let world_per_px = 1.0 / (vp.px_scale() * model_scale).max(1e-9);
    (0.75 * world_per_px).max(1e-4)
}

/// Output of [`composite_3d_solids_zbuf`]: rasterized triangle count plus host handles shaded.
#[derive(Default)]
pub(crate) struct ZBuf3dOutput {
    pub tris: usize,
    pub shaded_handles: HashSet<Handle>,
}

/// Compile 3D solids via `acadrust::render::compile` (`ShadedWithEdges`) and composite them
/// into `pixmap` using an `f32` Z-buffer + two-sided Gouraud headlight shading + depth-tested
/// visible crease edges.
pub(crate) fn composite_3d_solids_zbuf(
    doc: &CadDocument,
    layout_name: &str,
    vp: &Viewport,
    theme: ThemeMode,
    pixmap: &mut Pixmap,
) -> Result<ZBuf3dOutput, String> {
    let Some(mut pruned_doc) = prune_doc_for_3d_solids(doc) else {
        return Ok(ZBuf3dOutput::default());
    };
    let space = if layout_name.is_empty() || layout_name.eq_ignore_ascii_case("Model") {
        DisplaySpace::Model
    } else {
        DisplaySpace::Layout(layout_name.to_string())
    };
    // Holes are placed in WCS; a layout maps model geometry through its viewports, so only the
    // model space walk takes them (a layout keeps `acadrust`'s own clip).
    let inverted_clips = if matches!(space, DisplaySpace::Model) {
        detach_inverted_clips(&mut pruned_doc)
    } else {
        None
    };
    let chord_tol = adaptive_chord_tolerance(&pruned_doc, layout_name, vp);
    let opts = CompileOptions {
        solid_style: SolidStyle::ShadedWithEdges,
        visual_style: VisualStyleRequest::Standard(StandardVisualStyle::ShadedWithEdges),
        space,
        skip_non_plot_layers: true,
        linetypes: Some(false),
        chord_tolerance: Some(chord_tol),
        max_vertices: Some(16_000_000),
        ..CompileOptions::default()
    };
    let timer = crate::cad_trace::is_enabled().then(std::time::Instant::now);
    let scene = compile(&pruned_doc, &opts);
    crate::cad_trace!("render.3d_compile", "us" => timer.map(|t| t.elapsed().as_micros()),
        "fills" => scene.fills.len(), "strokes" => scene.strokes.len());
    let raster_timer = timer.map(|_| std::time::Instant::now());
    let budget_hit = scene
        .skipped
        .iter()
        .any(|s| s.reason == acadrust::render::VERTEX_BUDGET_EXCEEDED);
    if budget_hit {
        crate::cad_flow_step!(
            "render.3d_zbuf",
            format!("layout={layout_name},tol={chord_tol:.4}"),
            "vertex_budget_exceeded"
        );
    }
    let mut solid_handles: HashSet<Handle> = HashSet::new();
    let mut z_min = f64::INFINITY;
    let mut z_max = f64::NEG_INFINITY;
    for fill in &scene.fills {
        if fill.background || fill.normals.is_empty() || fill.triangles.len() < 3 {
            continue;
        }
        solid_handles.insert(fill.source.handle);
        for p in &fill.triangles {
            if p.z.is_finite() {
                z_min = z_min.min(p.z);
                z_max = z_max.max(p.z);
            }
        }
    }
    if solid_handles.is_empty() {
        return Ok(ZBuf3dOutput::default());
    }
    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    let _zbuf_mem =
        crate::memory_budget::reserve("3d z-buffer", w.saturating_mul(h).saturating_mul(4))?;
    let mut zbuf = vec![f32::NEG_INFINITY; w * h];
    let mut tris_drawn = 0usize;
    let mut fb = ZBufTarget {
        data: pixmap.data_mut(),
        zbuf: &mut zbuf,
        w,
        h,
        theme,
    };
    let no_holes: Arc<[HolePx]> = Arc::from(Vec::new());
    let mut hole_cache: HashMap<Arc<[Handle]>, Arc<[HolePx]>> = HashMap::new();
    let mut holes_for = |path: &Arc<[Handle]>| -> Arc<[HolePx]> {
        let Some(clips) = inverted_clips.as_ref() else {
            return no_holes.clone();
        };
        hole_cache
            .entry(path.clone())
            .or_insert_with(|| Arc::from(holes_to_px(clips.hole_rings(&pruned_doc, path), vp)))
            .clone()
    };
    for fill in &scene.fills {
        crate::cache_version::check_cancelled()?;
        if fill.background || fill.normals.is_empty() || fill.triangles.len() < 3 {
            continue;
        }
        let holes = holes_for(&fill.source.insert_path);
        tris_drawn += rasterize_fill(&mut fb, fill, vp, &holes)?;
    }
    // Scale-adaptive depth bias relative to scene Z span.
    let depth_bias = ((z_max - z_min).max(1e-3) * 1.5e-3) as f32;
    let edge_rgb = match theme {
        ThemeMode::Dark => [214u8, 222, 232],
        ThemeMode::Bw => [16u8, 16, 16],
        ThemeMode::Light => [38u8, 46, 56],
    };
    for stroke in &scene.strokes {
        crate::cache_version::check_cancelled()?;
        if stroke.path == DrawPath::Dedicated && solid_handles.contains(&stroke.source.handle) {
            let holes = holes_for(&stroke.source.insert_path);
            rasterize_stroke_ztested(&mut fb, stroke, vp, depth_bias, edge_rgb, &holes);
        }
    }
    crate::cad_trace!("render.3d_raster", "us" => raster_timer.map(|t| t.elapsed().as_micros()),
        "triangles" => tris_drawn, "shaded_handles" => solid_handles.len());
    Ok(ZBuf3dOutput {
        tris: tris_drawn,
        shaded_handles: solid_handles,
    })
}

struct ZBufTarget<'a> {
    data: &'a mut [u8],
    zbuf: &'a mut [f32],
    w: usize,
    h: usize,
    theme: ThemeMode,
}

#[inline]
fn shade_rgb(base: [u8; 3], n: [f32; 3]) -> [u8; 3] {
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    let (nx, ny, nz) = if len > 1e-6 {
        (n[0] / len, n[1] / len, n[2] / len)
    } else {
        (0.0, 0.0, 1.0)
    };
    // Camera-attached CAD headlight `(0.28, 0.38, 0.88)` (normalized).
    let (lx, ly, lz) = (0.280_306_f32, 0.380_415_f32, 0.880_962_f32);
    let ndotl = (nx * lx + ny * ly + nz * lz).abs();
    // Blinn-Phong half-vector `normalize(L + (0, 0, 1))`.
    let (hx, hy, hz) = (0.147_44_f32, 0.200_10_f32, 0.968_61_f32);
    let ndoth = (nx * hx + ny * hy + nz * hz).abs();
    let spec = 0.14_f32 * ndoth.powi(24);
    let lit = 0.28_f32 + 0.62_f32 * ndotl;
    [
        (f32::from(base[0]) * lit + 255.0 * spec).round().clamp(0.0, 255.0) as u8,
        (f32::from(base[1]) * lit + 255.0 * spec).round().clamp(0.0, 255.0) as u8,
        (f32::from(base[2]) * lit + 255.0 * spec).round().clamp(0.0, 255.0) as u8,
    ]
}

#[inline]
fn unit_vec3(v: Vector3) -> [f32; 3] {
    let l = v.length();
    if l.is_finite() && l > 1e-9 {
        [(v.x / l) as f32, (v.y / l) as f32, (v.z / l) as f32]
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn fill_base_rgb(fill: &Fill, idx: usize, theme: ThemeMode) -> [u8; 3] {
    let raw = if let Some(&c) = fill.vertex_rgb.get(idx) {
        c
    } else if fill.style.aci7 {
        match theme {
            ThemeMode::Dark => [188, 198, 210],
            ThemeMode::Bw => [212, 212, 212],
            ThemeMode::Light => [196, 204, 214],
        }
    } else {
        fill.style.rgb
    };
    if theme == ThemeMode::Bw {
        let luma = (0.299 * f32::from(raw[0]) + 0.587 * f32::from(raw[1]) + 0.114 * f32::from(raw[2]))
            .round()
            .clamp(0.0, 255.0) as u8;
        [luma, luma, luma]
    } else {
        raw
    }
}

fn rasterize_fill(
    fb: &mut ZBufTarget<'_>,
    fill: &Fill,
    vp: &Viewport,
    holes: &[HolePx],
) -> Result<usize, String> {
    let mut drawn = 0usize;
    let has_vnorm = fill.normals.len() == fill.triangles.len();
    let wf = fb.w as i32;
    let hf = fb.h as i32;
    let tri_count = fill.triangles.len() / 3;
    for t in 0..tri_count {
        if t & 4095 == 0 {
            crate::cache_version::check_cancelled()?;
        }
        let i0 = t * 3;
        let (a, b, c) = (fill.triangles[i0], fill.triangles[i0 + 1], fill.triangles[i0 + 2]);
        if !(a.x.is_finite() && a.y.is_finite() && a.z.is_finite()
            && b.x.is_finite() && b.y.is_finite() && b.z.is_finite()
            && c.x.is_finite() && c.y.is_finite() && c.z.is_finite())
        {
            continue;
        }
        let (ax, ay) = vp.to_px_f64(a.x, a.y);
        let (bx, by) = vp.to_px_f64(b.x, b.y);
        let (cx, cy) = vp.to_px_f64(c.x, c.y);
        let area = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
        if !area.is_finite() || area.abs() < 1e-6 {
            continue;
        }
        let min_x = (ax.min(bx).min(cx).floor() as i32).max(0);
        let max_x = (ax.max(bx).max(cx).ceil() as i32).min(wf - 1);
        let min_y = (ay.min(by).min(cy).floor() as i32).max(0);
        let max_y = (ay.max(by).max(cy).ceil() as i32).min(hf - 1);
        if min_x > max_x || min_y > max_y {
            continue;
        }
        let (n0, n1, n2) = if has_vnorm {
            (
                unit_vec3(fill.normals[i0]),
                unit_vec3(fill.normals[i0 + 1]),
                unit_vec3(fill.normals[i0 + 2]),
            )
        } else {
            let fn_v = unit_vec3((b - a).cross(&(c - a)));
            (fn_v, fn_v, fn_v)
        };
        let base_rgb = fill_base_rgb(fill, i0, fb.theme);
        let inv_area = 1.0 / area;
        for py in min_y..=max_y {
            let sy = py as f64 + 0.5;
            for px in min_x..=max_x {
                let sx = px as f64 + 0.5;
                let w0 = ((bx - sx) * (cy - sy) - (by - sy) * (cx - sx)) * inv_area;
                let w1 = ((cx - sx) * (ay - sy) - (cy - sy) * (ax - sx)) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                    continue;
                }
                if !holes.is_empty() && in_hole(holes, sx, sy) {
                    continue;
                }
                let z = (w0 * a.z + w1 * b.z + w2 * c.z) as f32;
                let idx = (py as usize) * fb.w + (px as usize);
                if z > fb.zbuf[idx] {
                    fb.zbuf[idx] = z;
                    let (f0, f1, f2) = (w0 as f32, w1 as f32, w2 as f32);
                    let interp_n = [
                        f0 * n0[0] + f1 * n1[0] + f2 * n2[0],
                        f0 * n0[1] + f1 * n1[1] + f2 * n2[1],
                        f0 * n0[2] + f1 * n1[2] + f2 * n2[2],
                    ];
                    let rgb = shade_rgb(base_rgb, interp_n);
                    let o = idx * 4;
                    fb.data[o] = rgb[0];
                    fb.data[o + 1] = rgb[1];
                    fb.data[o + 2] = rgb[2];
                    fb.data[o + 3] = 255;
                }
            }
        }
        drawn += 1;
    }
    Ok(drawn)
}

fn rasterize_stroke_ztested(
    fb: &mut ZBufTarget<'_>,
    stroke: &Stroke,
    vp: &Viewport,
    depth_bias: f32,
    rgb: [u8; 3],
    holes: &[HolePx],
) {
    let n = stroke.points.len();
    if n < 2 {
        return;
    }
    let segs = if stroke.closed { n } else { n - 1 };
    let wf = fb.w as i32;
    let hf = fb.h as i32;
    for i in 0..segs {
        let a = stroke.points[i];
        let b = stroke.points[(i + 1) % n];
        if !(a.x.is_finite() && a.y.is_finite() && a.z.is_finite()
            && b.x.is_finite() && b.y.is_finite() && b.z.is_finite())
        {
            continue;
        }
        let (ax, ay) = vp.to_px_f64(a.x, a.y);
        let (bx, by) = vp.to_px_f64(b.x, b.y);
        let steps = (bx - ax).abs().max((by - ay).abs()).ceil().clamp(1.0, 4096.0) as usize;
        for s in 0..=steps {
            let t = s as f64 / steps as f64;
            let px = (ax + (bx - ax) * t).round() as i32;
            let py = (ay + (by - ay) * t).round() as i32;
            if px < 0 || px >= wf || py < 0 || py >= hf {
                continue;
            }
            if !holes.is_empty() && in_hole(holes, f64::from(px) + 0.5, f64::from(py) + 0.5) {
                continue;
            }
            let z = (a.z + (b.z - a.z) * t) as f32;
            let idx = (py as usize) * fb.w + (px as usize);
            if z + depth_bias >= fb.zbuf[idx] {
                let o = idx * 4;
                // Blend edge at ~70% opacity for smooth visual integration.
                fb.data[o] = ((u16::from(rgb[0]) * 180 + u16::from(fb.data[o]) * 75) / 255) as u8;
                fb.data[o + 1] =
                    ((u16::from(rgb[1]) * 180 + u16::from(fb.data[o + 1]) * 75) / 255) as u8;
                fb.data[o + 2] =
                    ((u16::from(rgb[2]) * 180 + u16::from(fb.data[o + 2]) * 75) / 255) as u8;
                fb.data[o + 3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::acis::primitives::build_box;
    use acadrust::entities::Solid3D;
    use acadrust::objects::{Dictionary, SpatialFilter, XRecord};
    use acadrust::tables::BlockRecord;
    use acadrust::types::Vector2;

    /// Block `BLK3D` holding a red `[0..100]²` box, inserted at the origin with a
    /// `[25..75]²` `XCLIP`, inverted via `ACAD_XREC_ROUNDTRIP` 70=1 when asked (#1760).
    fn clipped_box_doc(inverted: bool) -> CadDocument {
        let mut doc = CadDocument::new();
        let br_h = doc.allocate_handle();
        let mut blk = BlockRecord::new("BLK3D");
        blk.handle = br_h;
        doc.block_records.add(blk).unwrap();
        // `build_box` takes the box CENTER.
        let body = build_box([50.0, 50.0, 0.0], 100.0, 100.0, 10.0);
        let mut solid = Solid3D::from_sat(&body.to_sat_string());
        solid.common.owner_handle = br_h;
        solid.common.color = acadrust::Color::Rgb { r: 220, g: 40, b: 40 };
        doc.add_entity(EntityType::Solid3D(Box::new(solid))).unwrap();

        let root_h = doc.allocate_handle();
        let mut ins = Insert::new("BLK3D", Vector3::new(0.0, 0.0, 0.0));
        ins.common.xdictionary_handle = Some(root_h);
        let ins_h = doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

        let sf_h = doc.allocate_handle();
        let filter_h = doc.allocate_handle();
        let mut sf = SpatialFilter::new();
        sf.handle = sf_h;
        sf.owner = filter_h;
        sf.boundary_points = vec![Vector2::new(25.0, 25.0), Vector2::new(75.0, 75.0)];
        sf.display_enabled = true;
        let mut filter_dic = Dictionary::new();
        filter_dic.handle = filter_h;
        filter_dic.owner = root_h;
        filter_dic.add_entry("SPATIAL", sf_h);
        let mut root_dic = Dictionary::new();
        root_dic.handle = root_h;
        root_dic.owner = ins_h;
        root_dic.add_entry("ACAD_FILTER", filter_h);
        if inverted {
            let inv_h = doc.allocate_handle();
            let mut inv_dic = Dictionary::new();
            inv_dic.handle = inv_h;
            inv_dic.owner = sf_h;
            let mut xr = XRecord::new();
            xr.handle = doc.allocate_handle();
            xr.owner = inv_h;
            xr.add_int16(70, 1);
            inv_dic.add_entry("ACAD_XREC_ROUNDTRIP", xr.handle);
            doc.objects.insert(xr.handle, ObjectType::XRecord(xr));
            doc.objects.insert(inv_h, ObjectType::Dictionary(inv_dic));
        }
        doc.objects.insert(sf_h, ObjectType::SpatialFilter(Box::new(sf)));
        doc.objects.insert(filter_h, ObjectType::Dictionary(filter_dic));
        doc.objects.insert(root_h, ObjectType::Dictionary(root_dic));
        doc
    }

    /// Whether the rendered pixel at WCS `(x, y)` is still the white background.
    fn is_background(doc: &CadDocument, layout: &str, x: f64, y: f64) -> bool {
        let vp = Viewport::new((-10.0, -10.0, 110.0, 110.0), 120, 0.0);
        let (pw, ph) = vp.dims();
        let mut pixmap = Pixmap::new(pw, ph).unwrap();
        pixmap.fill(tiny_skia::Color::WHITE);
        composite_3d_solids_zbuf(doc, layout, &vp, ThemeMode::Light, &mut pixmap)
            .expect("zbuf render");
        let (px, py) = vp.to_px_f64(x, y);
        let idx = (py.floor() as usize * pw as usize + px.floor() as usize) * 4;
        pixmap.data()[idx..idx + 3] == [255, 255, 255]
    }

    #[test]
    fn zbuf_inverted_xclip_cuts_hole_and_keeps_outside() {
        let doc = clipped_box_doc(true);
        assert!(
            is_background(&doc, "Model", 50.0, 50.0),
            "inverted XCLIP must cut the [25..75] hole out of the 3D solid"
        );
        assert!(
            !is_background(&doc, "Model", 12.0, 50.0),
            "inverted XCLIP must keep the 3D solid outside the hole"
        );
        assert!(!is_background(&doc, "Model", 90.0, 90.0));
        // The source document keeps its clip switched on; only the render copy is detached.
        assert!(doc.objects.values().any(
            |o| matches!(o, ObjectType::SpatialFilter(sf) if sf.display_enabled)
        ));
    }

    #[test]
    fn zbuf_plain_xclip_still_keeps_only_inside() {
        let doc = clipped_box_doc(false);
        assert!(!is_background(&doc, "Model", 50.0, 50.0));
        assert!(is_background(&doc, "Model", 12.0, 50.0));
        assert!(is_background(&doc, "Model", 90.0, 90.0));
    }

    #[test]
    fn zbuf_shades_and_occludes_overlapping_3d_boxes() {
        let mut doc = CadDocument::new();
        let low = build_box([0.0, 0.0, 0.0], 100.0, 100.0, 10.0);
        let mut low_ent = Solid3D::from_sat(&low.to_sat_string());
        low_ent.common.color = acadrust::Color::Rgb { r: 220, g: 40, b: 40 };
        doc.add_entity(EntityType::Solid3D(Box::new(low_ent))).unwrap();

        let high = build_box([25.0, 25.0, 20.0], 50.0, 50.0, 10.0);
        let mut high_ent = Solid3D::from_sat(&high.to_sat_string());
        high_ent.common.color = acadrust::Color::Rgb { r: 40, g: 120, b: 220 };
        doc.add_entity(EntityType::Solid3D(Box::new(high_ent))).unwrap();

        let vp = Viewport::new((-10.0, -10.0, 110.0, 110.0), 120, 0.0);
        let (pw, ph) = vp.dims();
        let mut pixmap = Pixmap::new(pw, ph).unwrap();
        pixmap.fill(tiny_skia::Color::WHITE);

        let out = composite_3d_solids_zbuf(&doc, "Model", &vp, ThemeMode::Light, &mut pixmap)
            .expect("zbuf render");
        assert!(
            out.tris >= 8,
            "expected >= 8 non-degenerate top/bottom box triangles, got {}",
            out.tris
        );
        assert!(
            !out.shaded_handles.is_empty(),
            "expected shaded solid handle to be recorded"
        );

        let (cx, cy) = vp.to_px_f64(50.0, 50.0);
        let idx = (cy.round() as usize * pw as usize + cx.round() as usize) * 4;
        let data = pixmap.data();
        assert!(
            data[idx + 2] > data[idx],
            "upper blue box must occlude lower red box at center: rgba={:?}",
            &data[idx..idx + 4]
        );
    }
}
