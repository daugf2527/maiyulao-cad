//! Render-backed `acadrust::render::compile` Stage-3 ACIS tessellation hook, `Underlay`
//! compilation, and embedded DWG preview thumbnail extraction.
//!
//! Pure-geometry explosion (`explode_blockless_dimension`, `explode_acis_or_mline`,
//! `project_exploded_entity_2d`, `SurfaceCache`, `OrthoCamera3D`) lives in
//! `cad_scene_ir::explode` and is re-exported here for backwards compatibility.

use acadrust::entities::Polyline3D;
use acadrust::types::Handle;
use acadrust::{CadDocument, EntityType};
use std::panic::{catch_unwind, AssertUnwindSafe};

pub use cad_scene_ir::explode::{
    explode_acis_or_mline, explode_acis_or_mline_with_doc, explode_blockless_dimension,
    is_blockless_dimension, project_exploded_entity_2d, LocalGeometry, OrthoCamera3D, SurfaceCache,
    MAX_DIM_EXPLODE_ENTITIES, MAX_EXPLODE_PRIMITIVES,
};

/// Stage-3 fallback to upstream `acadrust::render::compile` (curved B-rep tessellator for
/// NURBS/spheres/cylinders/cones/tori) registered into `cad_scene_ir::explode`.
pub(crate) fn acis_render_compile_stage3(
    ent: &EntityType,
    max_primitives: usize,
) -> (Vec<EntityType>, bool) {
    let mut out = Vec::new();
    let mut complete = true;
    let mut single = CadDocument::new();
    let mut cloned = ent.clone();
    cloned.common_mut().handle = Handle::NULL;
    if single.add_entity(cloned).is_ok() {
        let mut opts = acadrust::render::CompileOptions::default();
        opts.solid_style = acadrust::render::SolidStyle::Wireframe;
        opts.linetypes = Some(false);
        opts.max_vertices = Some(max_primitives * 4);
        let scene = acadrust::render::compile(&single, &opts);
        complete = scene.skipped.is_empty() && scene.fallbacks.is_empty();
        let common = ent.common();
        for stroke in scene.strokes {
            if out.len() >= max_primitives {
                break;
            }
            // Only accept genuine ACIS B-rep tessellation strokes, never extents fallback boxes.
            if stroke.path != acadrust::render::DrawPath::Dedicated {
                continue;
            }
            if stroke.points.len() >= 2 {
                let mut pts = stroke.points;
                if stroke.closed && pts.len() >= 3 {
                    if let Some(&first) = pts.first() {
                        pts.push(first);
                    }
                }
                let mut pl = Polyline3D::from_points(pts);
                pl.common = common.clone();
                pl.common.handle = Handle::NULL;
                out.push(EntityType::Polyline3D(pl));
            }
        }
    }
    (out, complete)
}

/// Compile a `PDF`/`DWF`/`DGN` `Underlay` entity through `acadrust::render::compile` (with
/// host/underlay resource directory discovery) into 2D world strokes `(points, closed)` and
/// filled contours. Falls back to the underlay's `world_clip_boundary()` if external PDF bytes
/// are unavailable on disk so valid underlays are never silently dropped as unsupported.
pub fn compile_underlay_primitives(
    doc: &CadDocument,
    underlay: &acadrust::entities::Underlay,
    host_dir: Option<&std::path::Path>,
) -> (Vec<(Vec<[f64; 2]>, bool)>, Vec<Vec<Vec<[f64; 2]>>>) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let mut strokes_out: Vec<(Vec<[f64; 2]>, bool)> = Vec::new();
        let mut fills_out: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();

        let mut single = CadDocument::new();
        if let Some(def_obj) = doc.objects.get(&underlay.definition_handle) {
            single
                .objects
                .insert(underlay.definition_handle, def_obj.clone());
        }
        let mut cloned = underlay.clone();
        cloned.common.handle = Handle::NULL;
        if single.add_entity(EntityType::Underlay(cloned)).is_ok() {
            let mut opts = acadrust::render::CompileOptions::default();
            opts.max_vertices = Some(MAX_EXPLODE_PRIMITIVES * 4);
            if let Some(dir) = host_dir {
                opts.resource_dirs.push(dir.to_path_buf());
                for sub in ["underlays", "pdf", "assets", "xrefs"] {
                    let candidate = dir.join(sub);
                    if candidate.is_dir() {
                        opts.resource_dirs.push(candidate);
                    }
                }
            }
            let scene = acadrust::render::compile(&single, &opts);
            for stroke in scene.strokes {
                if strokes_out.len() >= MAX_EXPLODE_PRIMITIVES {
                    break;
                }
                if stroke.points.len() >= 2 {
                    let pts: Vec<[f64; 2]> = stroke
                        .points
                        .into_iter()
                        .filter(|p| p.x.is_finite() && p.y.is_finite())
                        .map(|p| [p.x, p.y])
                        .collect();
                    if pts.len() >= 2 {
                        strokes_out.push((pts, stroke.closed));
                    }
                }
            }
            for fill in scene.fills {
                if fills_out.len() >= MAX_EXPLODE_PRIMITIVES {
                    break;
                }
                let mut contours = Vec::new();
                for tri in fill.triangles.chunks_exact(3) {
                    let ring = vec![
                        [tri[0].x, tri[0].y],
                        [tri[1].x, tri[1].y],
                        [tri[2].x, tri[2].y],
                    ];
                    if ring.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
                        contours.push(ring);
                    }
                }
                if !contours.is_empty() {
                    fills_out.push(contours);
                }
            }
        }

        if strokes_out.is_empty() && fills_out.is_empty() {
            let boundary: Vec<[f64; 2]> = underlay
                .world_clip_boundary()
                .into_iter()
                .filter(|p| p.x.is_finite() && p.y.is_finite())
                .map(|p| [p.x, p.y])
                .collect();
            if boundary.len() >= 3 {
                strokes_out.push((boundary, true));
            }
        }
        (strokes_out, fills_out)
    }));
    res.unwrap_or_default()
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DwgPreviewOutcome {
    pub ok: bool,
    pub out_path: String,
    pub format: String,
    pub size_kb: f64,
}

/// Extract the embedded native DWG preview thumbnail (`doc.preview`) with zero rendering cost.
pub fn extract_dwg_preview_file(
    path_str: &str,
    out_path_str: &str,
) -> Result<DwgPreviewOutcome, String> {
    let out_p = std::path::Path::new(out_path_str);
    crate::writeback::refuse_source_overwrite(&[std::path::Path::new(path_str)], out_p)?;
    let cached = crate::load_cad_doc_cached(path_str)?;
    let Some(ref preview) = cached.doc.preview else {
        return Err("NoEmbeddedPreview: drawing does not contain an embedded DWG thumbnail".to_string());
    };
    if preview.data.is_empty() {
        return Err("NoEmbeddedPreview: embedded DWG thumbnail payload is empty".to_string());
    }
    let (fmt_name, bytes): (&str, Vec<u8>) = match preview.format {
        acadrust::PreviewFormat::Png => ("png", preview.data.clone()),
        acadrust::PreviewFormat::Wmf => ("wmf", preview.data.clone()),
        acadrust::PreviewFormat::Bmp => {
            if preview.data.starts_with(b"BM") {
                ("bmp", preview.data.clone())
            } else if preview.data.len() >= 40 {
                let hdr_sz = u32::from_le_bytes([
                    preview.data[0],
                    preview.data[1],
                    preview.data[2],
                    preview.data[3],
                ]) as usize;
                let bit_count = u16::from_le_bytes([preview.data[14], preview.data[15]]);
                let clr_used = u32::from_le_bytes([
                    preview.data[32],
                    preview.data[33],
                    preview.data[34],
                    preview.data[35],
                ]) as usize;
                let palette = if clr_used > 0 {
                    clr_used
                } else if bit_count <= 8 {
                    1usize << bit_count
                } else {
                    0
                };
                let pixel_off = 14usize
                    .saturating_add(hdr_sz)
                    .saturating_add(palette.saturating_mul(4));
                let total_sz = 14usize.saturating_add(preview.data.len());
                let mut bmp = Vec::with_capacity(total_sz);
                bmp.extend_from_slice(b"BM");
                bmp.extend_from_slice(&(total_sz as u32).to_le_bytes());
                bmp.extend_from_slice(&0u32.to_le_bytes());
                bmp.extend_from_slice(&(pixel_off as u32).to_le_bytes());
                bmp.extend_from_slice(&preview.data);
                ("bmp", bmp)
            } else {
                ("bmp", preview.data.clone())
            }
        }
    };
    if let Some(parent) = out_p.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating preview output directory: {e}"))?;
        }
    }
    std::fs::write(out_p, &bytes).map_err(|e| format!("Failed writing preview: {e}"))?;
    let size_kb = (bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0;
    Ok(DwgPreviewOutcome {
        ok: true,
        out_path: out_path_str.to_string(),
        format: fmt_name.to_string(),
        size_kb,
    })
}
