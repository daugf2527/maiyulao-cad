//! Software Z-buffer shaded 3D solid rasterizer backed by upstream `acadrust::render::compile`
//! (`SolidStyle::ShadedWithEdges`). Zero hand-rolled ACIS tessellation: we consume `Scene.fills`
//! (with smooth normals) and `Scene.strokes` (occluded crease/edge lines) directly from `acadrust`,
//! then composite underneath 2D annotations/leaders/dimensions.

use std::collections::HashSet;

use acadrust::render::{
    compile, CompileOptions, DisplaySpace, DrawPath, EntityRef, Fill, SolidStyle,
    StandardVisualStyle, Stroke, VisualStyleRequest,
};
use acadrust::types::{Handle, Vector3};
use acadrust::{CadDocument, Color, EntityType};
use tiny_skia::Pixmap;

use crate::render::{PaletteLut, PixelProjector, ThemeMode, Viewport};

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
    lut: &PaletteLut,
    pixmap: &mut Pixmap,
) -> Result<ZBuf3dOutput, String> {
    let theme = lut.theme;
    let Some(pruned_doc) = prune_doc_for_3d_solids(doc) else {
        return Ok(ZBuf3dOutput::default());
    };
    let space = if layout_name.is_empty() || layout_name.eq_ignore_ascii_case("Model") {
        DisplaySpace::Model
    } else {
        DisplaySpace::Layout(layout_name.to_string())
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
    for fill in &scene.fills {
        crate::cache_version::check_cancelled()?;
        if fill.background || fill.normals.is_empty() || fill.triangles.len() < 3 {
            continue;
        }
        // Same plot-style table the 2D, SVG and PDF paths resolve through (#1759).
        let ctb_rgb = resolve_source_aci(doc, &fill.source).and_then(|aci| lut.ctb_solid_rgb(aci));
        tris_drawn += rasterize_fill(&mut fb, fill, vp, ctb_rgb)?;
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
            rasterize_stroke_ztested(&mut fb, stroke, vp, depth_bias, edge_rgb);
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

/// ACI the source entity of a compiled primitive ends up with after `ByBlock` / `ByLayer`
/// inheritance down its insert chain (layer `0` children take the insert's layer), or `None`
/// for a TrueColor result, which plot styles leave alone.
fn resolve_source_aci(doc: &CadDocument, source: &EntityRef) -> Option<u8> {
    let mut color = Color::Index(7);
    let mut layer = "";
    for (depth, h) in source.insert_path.iter().chain(std::iter::once(&source.handle)).enumerate() {
        let common = doc.get_entity(*h)?.common();
        // Single-source layer-0 rule shared with the 2D walkers (#1727).
        let eff_layer = cad_kernel::effective_child_layer(common.layer.as_str(), layer, depth);
        color = match common.color {
            Color::ByBlock | Color::Index(0) => color,
            Color::ByLayer | Color::None => doc
                .layers
                .get(eff_layer)
                .map(|l| l.color)
                .unwrap_or(Color::Index(7)),
            other => other,
        };
        layer = eff_layer;
    }
    match color {
        Color::Index(idx @ 1..=255) => Some(idx),
        Color::ByLayer | Color::ByBlock | Color::Index(0) => Some(7),
        _ => None,
    }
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

fn fill_base_rgb(fill: &Fill, idx: usize, theme: ThemeMode, ctb_rgb: Option<[u8; 3]>) -> [u8; 3] {
    let raw = if let Some(c) = ctb_rgb {
        c
    } else if let Some(&c) = fill.vertex_rgb.get(idx) {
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
    ctb_rgb: Option<[u8; 3]>,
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
        let base_rgb = fill_base_rgb(fill, i0, fb.theme, ctb_rgb);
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

    #[test]
    fn zbuf_shades_and_occludes_overlapping_3d_boxes() {
        // `build_box` takes the box CENTER: the low box spans x/y 0..100, z 0..10 and the
        // high box x/y 25..75, z 20..30.
        let mut doc = CadDocument::new();
        let low = build_box([50.0, 50.0, 5.0], 100.0, 100.0, 10.0);
        let mut low_ent = Solid3D::from_sat(&low.to_sat_string());
        low_ent.common.color = acadrust::Color::Rgb { r: 220, g: 40, b: 40 };
        doc.add_entity(EntityType::Solid3D(Box::new(low_ent))).unwrap();

        let high = build_box([50.0, 50.0, 25.0], 50.0, 50.0, 10.0);
        let mut high_ent = Solid3D::from_sat(&high.to_sat_string());
        high_ent.common.color = acadrust::Color::Rgb { r: 40, g: 120, b: 220 };
        doc.add_entity(EntityType::Solid3D(Box::new(high_ent))).unwrap();

        let vp = Viewport::new((-10.0, -10.0, 110.0, 110.0), 120, 0.0);
        let (pw, ph) = vp.dims();
        let mut pixmap = Pixmap::new(pw, ph).unwrap();
        pixmap.fill(tiny_skia::Color::WHITE);

        let lut = PaletteLut::new_with_ctb(ThemeMode::Light, None);
        let out = composite_3d_solids_zbuf(&doc, "Model", &vp, &lut, &mut pixmap)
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

        let top = dominant_rgb(&pixmap, &vp, (35.0, 35.0), (65.0, 65.0)).map(i32::from);
        assert!(
            top[2] > top[0] + 40 && top[2] > top[1] + 40,
            "upper blue box must occlude lower red box over its footprint: {top:?}"
        );
        let low_only = dominant_rgb(&pixmap, &vp, (5.0, 5.0), (20.0, 20.0)).map(i32::from);
        assert!(
            low_only[0] > low_only[1] + 40 && low_only[0] > low_only[2] + 40,
            "lower red box must stay visible outside the upper box: {low_only:?}"
        );
    }

    /// Most common RGB over the world rectangle `lo..hi`. Shaded flat faces fill it with one
    /// uniform color, so the thin `ShadedWithEdges` crease lines can never outvote the fill,
    /// while a rectangle the solid does not cover reads the white background.
    fn dominant_rgb(pixmap: &Pixmap, vp: &Viewport, lo: (f64, f64), hi: (f64, f64)) -> [u8; 3] {
        let (x0, y0) = vp.to_px_f64(lo.0, lo.1);
        let (x1, y1) = vp.to_px_f64(hi.0, hi.1);
        let (min_x, max_x) = (x0.min(x1).round() as usize, x0.max(x1).round() as usize);
        let (min_y, max_y) = (y0.min(y1).round() as usize, y0.max(y1).round() as usize);
        let pw = pixmap.width() as usize;
        let d = pixmap.data();
        let mut counts = std::collections::HashMap::<[u8; 3], usize>::new();
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let idx = (py * pw + px) * 4;
                *counts.entry([d[idx], d[idx + 1], d[idx + 2]]).or_default() += 1;
            }
        }
        counts
            .into_iter()
            .max_by_key(|&(rgb, n)| (n, rgb))
            .map(|(rgb, _)| rgb)
            .expect("sample rectangle covers pixels")
    }

    /// Render one box of `color` spanning x/y 0..100, z 0..10 and return the shaded RGB of
    /// its top face (the dominant color over the face interior 10..90).
    ///
    /// `build_box` takes the box CENTER, so the box is centered at (50, 50, 5); centering it
    /// at the origin left most of the sampled interior on the white background.
    fn face_rgb_of_box(color: acadrust::Color, lut: &PaletteLut) -> [u8; 3] {
        let mut doc = CadDocument::new();
        let solid = build_box([50.0, 50.0, 5.0], 100.0, 100.0, 10.0);
        let mut ent = Solid3D::from_sat(&solid.to_sat_string());
        ent.common.color = color;
        doc.add_entity(EntityType::Solid3D(Box::new(ent))).unwrap();
        let vp = Viewport::new((-10.0, -10.0, 110.0, 110.0), 120, 0.0);
        let (pw, ph) = vp.dims();
        let mut pixmap = Pixmap::new(pw, ph).unwrap();
        pixmap.fill(tiny_skia::Color::WHITE);
        let out = composite_3d_solids_zbuf(&doc, "Model", &vp, lut, &mut pixmap).expect("zbuf render");
        assert!(out.tris > 0, "box must rasterize");
        dominant_rgb(&pixmap, &vp, (10.0, 10.0), (90.0, 90.0))
    }

    fn mono_ctb_for_aci1() -> crate::ctb::CtbMap {
        let mut map = crate::ctb::CtbMap::new();
        map.insert(
            1,
            crate::ctb::CtbStyle { rgb: Some((0, 0, 0)), lineweight_mm: None, grayscale: false, screen: 100 },
        );
        map
    }

    #[test]
    fn zbuf_applies_ctb_color_to_aci_solids() {
        let plain = PaletteLut::new_with_ctb(ThemeMode::Light, None);
        let red = face_rgb_of_box(acadrust::Color::Index(1), &plain).map(i32::from);
        assert!(
            red[0] > 100 && red[0] > red[1] + 40 && red[0] > red[2] + 40,
            "without a CTB an ACI 1 solid stays red: {red:?}"
        );

        let ctb = mono_ctb_for_aci1();
        let mono = PaletteLut::new_with_ctb(ThemeMode::Light, Some(&ctb));
        let black = face_rgb_of_box(acadrust::Color::Index(1), &mono).map(i32::from);
        assert!(
            black.iter().all(|&c| c < 80),
            "a CTB mapping ACI 1 to black must darken the shaded solid like 2D fills (#1759): {black:?}"
        );
    }

    #[test]
    fn zbuf_leaves_truecolor_and_unstyled_aci_solids_alone_under_ctb() {
        let ctb = mono_ctb_for_aci1();
        let mono = PaletteLut::new_with_ctb(ThemeMode::Light, Some(&ctb));
        let plain = PaletteLut::new_with_ctb(ThemeMode::Light, None);
        let rgb = acadrust::Color::Rgb { r: 220, g: 40, b: 40 };
        let rgb_face = face_rgb_of_box(rgb, &plain).map(i32::from);
        assert!(rgb_face[0] > rgb_face[2] + 40, "TrueColor solid must shade red: {rgb_face:?}");
        assert_eq!(face_rgb_of_box(rgb, &mono), face_rgb_of_box(rgb, &plain));
        let blue = acadrust::Color::Index(5);
        let blue_rgb = face_rgb_of_box(blue, &plain).map(i32::from);
        assert!(blue_rgb[2] > blue_rgb[0] + 40, "ACI 5 solid must shade blue: {blue_rgb:?}");
        assert_eq!(face_rgb_of_box(blue, &mono), face_rgb_of_box(blue, &plain));
    }

    /// `resolve_source_aci` follows the shared layer-0 rule (`effective_child_layer`): a block
    /// child on layer `0` (or with an empty layer) takes the insert's layer, a child on its own
    /// layer keeps it, `ByBlock` takes the insert's color, and a top-level entity keeps its layer.
    #[test]
    fn resolve_source_aci_inherits_layer_zero_through_the_insert_chain() {
        use acadrust::entities::{Insert, Line};
        use acadrust::tables::{BlockRecord, Layer};
        use acadrust::Color;

        let mut doc = CadDocument::new();
        for (name, aci) in [("RED", 1u8), ("BLUE", 5u8)] {
            let mut ly = Layer::new(name);
            ly.color = Color::Index(aci);
            doc.layers.add(ly).expect("add layer");
        }
        let mut blk = BlockRecord::new("B");
        blk.handle = doc.allocate_handle();
        doc.block_records.add(blk).expect("add block");
        let mut ins = Insert::new("B", Vector3::new(0.0, 0.0, 0.0));
        ins.common.layer = "RED".to_string();
        ins.common.color = Color::ByLayer;
        let ins_h = doc.add_entity(EntityType::Insert(Box::new(ins))).expect("add insert");
        let mut add_line = |layer: &str, color: Color| {
            let mut ln = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
            ln.common.layer = layer.to_string();
            ln.common.color = color;
            doc.add_entity(EntityType::Line(ln)).expect("add line")
        };
        let on_zero = add_line("0", Color::ByLayer);
        let on_empty = add_line("", Color::ByLayer);
        let on_blue = add_line("BLUE", Color::ByLayer);
        let by_block = add_line("0", Color::ByBlock);
        let top_blue = add_line("BLUE", Color::ByLayer);

        let in_block = |h: Handle| EntityRef { handle: h, insert_path: vec![ins_h].into() };
        assert_eq!(resolve_source_aci(&doc, &in_block(on_zero)), Some(1), "layer 0 child takes RED");
        assert_eq!(resolve_source_aci(&doc, &in_block(on_empty)), Some(1), "empty layer child takes RED");
        assert_eq!(resolve_source_aci(&doc, &in_block(on_blue)), Some(5), "own layer wins over insert");
        assert_eq!(resolve_source_aci(&doc, &in_block(by_block)), Some(1), "ByBlock takes the insert color");
        let top = EntityRef { handle: top_blue, insert_path: Vec::<Handle>::new().into() };
        assert_eq!(resolve_source_aci(&doc, &top), Some(5), "top-level entity keeps its layer");
    }
}
