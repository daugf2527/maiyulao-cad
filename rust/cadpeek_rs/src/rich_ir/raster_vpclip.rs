//! Safe `RasterImage` decoding/clipping & non-rectangular PaperSpace `Viewport` (`VPCLIP`) extraction.
//!
//! # AutoCAD `RasterImage` Coordinate Conventions
//! - `img.insertion_point` is the **bottom-left** corner of the image in CAD WCS.
//! - `img.u_vector` is the single-pixel step along +X (left -> right).
//! - `img.v_vector` is the single-pixel step along +Y (**bottom -> top**).
//! - Standard raster buffers (`decode_raster_image_safe`) store rows **top-down** (row 0 = top).
//!   When mapping top-down pixel `(px, py)` to CAD world space (e.g. for `tiny_skia::Transform`):
//!   - `top_left = origin + v_vec * (height as f64)`
//!   - `dx = u_vec`
//!   - `dy = -v_vec`
//! - `ClipBoundary::vertices` are stored in AutoCAD pixel coordinates where `(0, 0)` is the center
//!   of the top-left pixel and `(-0.5, -0.5)` .. `(width - 0.5, height - 0.5)` spans the full quad
//!   (matching `acadrust::entities::ClipBoundary::full_image`). Mapping `(px, py)` to world space:
//!   `world = origin + u_vec * (px + 0.5) + v_vec * (height - 0.5 - py)`.

use acadrust::entities::{ClipMode, ClipType, ImageDisplayFlags, RasterImage, Viewport};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, EntityType};
use image::{ImageFormat, ImageReader, Limits};
use std::f64::consts::{PI, TAU};
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::sync::Arc;
use std::path::{Path, PathBuf};

/// Security caps against image decompression bombs
pub const MAX_RASTER_FILE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_RASTER_PIXELS: u64 = 64_000_000;

const MAX_RASTER_DIM: u32 = 65_535;

#[derive(Debug, Clone)]
pub struct DecodedRasterImage {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8 pixels (top-down row-major) ready for `tiny_skia::Pixmap::from_vec` / `PixmapRef::from_bytes`.
    pub rgba_premul: Vec<u8>,
    /// Original JPEG bytes when source was JPEG (enables zero-reencode `/DCTDecode` PDF passthrough in `krilla`).
    pub raw_jpeg: Option<Arc<Vec<u8>>>,
    pub source_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct RasterQuadSpec {
    pub resolved_path: PathBuf,
    /// World-space origin (bottom-left pixel corner in CAD WCS, after applying `mat`).
    /// For top-down raster rendering, use `top_left = origin + v_vec * height`, `dx = u_vec`, `dy = -v_vec`.
    pub origin: [f64; 2],
    /// Single-pixel X vector in world space.
    pub u_vec: [f64; 2],
    /// Single-pixel Y vector in world space (bottom-to-top in WCS).
    pub v_vec: [f64; 2],
    pub pixel_size: [u32; 2],
    /// Optional world-space clipping polygon (rectangle expanded to 4 corners, or N-gon).
    pub clip_polygon: Option<Vec<[f64; 2]>>,
    /// True if clipping removes interior (`ClipMode::Inside` / inverted) rather than keeping interior.
    pub clip_inverted: bool,
    /// Fade/opacity alpha in 0..=255 (respecting `img.fade` and entity transparency).
    pub alpha: u8,
}

#[inline]
fn apply_mat2d(mat: [f64; 6], x: f64, y: f64) -> [f64; 2] {
    [mat[0] * x + mat[1] * y + mat[4], mat[2] * x + mat[3] * y + mat[5]]
}

#[inline]
fn apply_mat2d_vec(mat: [f64; 6], vx: f64, vy: f64) -> [f64; 2] {
    [mat[0] * vx + mat[1] * vy, mat[2] * vx + mat[3] * vy]
}

#[inline]
fn all_finite(vals: &[f64]) -> bool {
    vals.iter().all(|v| v.is_finite())
}

/// Resolve the attached raster image path for `img` (looking up `img.definition_handle` in
/// `doc.objects` for `ObjectType::ImageDefinition`, falling back to `img.file_path`) strictly
/// through `crate::fidelity_ext::resolve_external_image_path` (obeying `CADPEEK_XREF_SANDBOX`).
pub fn resolve_raster_image_path(
    doc: &CadDocument,
    img: &RasterImage,
    parent_path: &Path,
) -> Option<PathBuf> {
    if let Some(def_handle) = img.definition_handle {
        if let Some(ObjectType::ImageDefinition(def)) = doc.objects.get(&def_handle) {
            let def_path = def.file_name.trim();
            if !def_path.is_empty() {
                if let Some(resolved) =
                    crate::fidelity_ext::resolve_external_image_path(def_path, parent_path)
                {
                    return Some(resolved);
                }
            }
        }
    }

    let direct = img.file_path.trim();
    if !direct.is_empty() {
        return crate::fidelity_ext::resolve_external_image_path(direct, parent_path);
    }

    None
}

/// Extract world-space `RasterQuadSpec` (including optional `clip_boundary` polygon in world coords).
/// Applies 2D affine matrix `mat = [a, b, c, d, tx, ty]` (`x' = a*x + b*y + tx`, `y' = c*x + d*y + ty`).
pub fn build_raster_quad_spec(
    doc: &CadDocument,
    img: &RasterImage,
    parent_path: &Path,
    mat: [f64; 6],
    entity_alpha: u8,
) -> Option<RasterQuadSpec> {
    if !all_finite(&mat)
        || !all_finite(&[
            img.insertion_point.x,
            img.insertion_point.y,
            img.u_vector.x,
            img.u_vector.y,
            img.v_vector.x,
            img.v_vector.y,
        ])
    {
        return None;
    }

    let resolved_path = resolve_raster_image_path(doc, img, parent_path)?;

    let (w_f, h_f) = if img.size.x.is_finite()
        && img.size.y.is_finite()
        && img.size.x > 0.0
        && img.size.y > 0.0
    {
        (img.size.x, img.size.y)
    } else if let Some(dh) = img.definition_handle {
        match doc.objects.get(&dh) {
            Some(ObjectType::ImageDefinition(def))
                if def.size_in_pixels.0 > 0 && def.size_in_pixels.1 > 0 =>
            {
                (def.size_in_pixels.0 as f64, def.size_in_pixels.1 as f64)
            }
            _ => return None,
        }
    } else {
        return None;
    };

    let pw = w_f.round().clamp(1.0, MAX_RASTER_DIM as f64) as u32;
    let ph = h_f.round().clamp(1.0, MAX_RASTER_DIM as f64) as u32;
    if (pw as u64).saturating_mul(ph as u64) > MAX_RASTER_PIXELS {
        return None;
    }

    let origin = apply_mat2d(mat, img.insertion_point.x, img.insertion_point.y);
    let u_vec = apply_mat2d_vec(mat, img.u_vector.x, img.u_vector.y);
    let v_vec = apply_mat2d_vec(mat, img.v_vector.x, img.v_vector.y);
    if u_vec[0].hypot(u_vec[1]) < 1e-15 || v_vec[0].hypot(v_vec[1]) < 1e-15 {
        return None;
    }

    let use_clip = img.clipping_enabled
        && img
            .flags
            .contains(ImageDisplayFlags::USE_CLIPPING_BOUNDARY)
        && img.clip_boundary.vertices.len() >= 2;

    let (clip_polygon, clip_inverted) = if use_clip {
        let poly_px: Vec<[f64; 2]> = if img.clip_boundary.clip_type == ClipType::Rectangular
            || img.clip_boundary.vertices.len() == 2
        {
            let p0 = img.clip_boundary.vertices[0];
            let p1 = img.clip_boundary.vertices[1];
            if !all_finite(&[p0.x, p0.y, p1.x, p1.y]) {
                return None;
            }
            let min_x = p0.x.min(p1.x);
            let max_x = p0.x.max(p1.x);
            let min_y = p0.y.min(p1.y);
            let max_y = p0.y.max(p1.y);
            vec![
                [min_x, min_y],
                [max_x, min_y],
                [max_x, max_y],
                [min_x, max_y],
            ]
        } else {
            let mut ring: Vec<[f64; 2]> = img
                .clip_boundary
                .vertices
                .iter()
                .filter(|v| v.x.is_finite() && v.y.is_finite())
                .map(|v| [v.x, v.y])
                .collect();
            if ring.len() >= 4 {
                if let (Some(first), Some(last)) = (ring.first().copied(), ring.last().copied()) {
                    if (first[0] - last[0]).hypot(first[1] - last[1]) < 1e-9 {
                        ring.pop();
                    }
                }
            }
            ring
        };

        if poly_px.len() >= 3 {
            let world_poly: Vec<[f64; 2]> = poly_px
                .into_iter()
                .map(|[px, py]| {
                    let sx = px + 0.5;
                    let sy = h_f - 0.5 - py;
                    [
                        origin[0] + u_vec[0] * sx + v_vec[0] * sy,
                        origin[1] + u_vec[1] * sx + v_vec[1] * sy,
                    ]
                })
                .collect();
            (
                Some(world_poly),
                img.clip_boundary.clip_mode == ClipMode::Inside,
            )
        } else {
            (None, false)
        }
    } else {
        (None, false)
    };

    let fade_factor = (100.0 - img.fade.min(100) as f64) / 100.0;
    let alpha = ((entity_alpha as f64) * fade_factor)
        .round()
        .clamp(0.0, 255.0) as u8;

    Some(RasterQuadSpec {
        resolved_path,
        origin,
        u_vec,
        v_vec,
        pixel_size: [pw, ph],
        clip_polygon,
        clip_inverted,
        alpha,
    })
}

/// Safely read & decode an image file (PNG/JPEG/BMP/TIFF/WebP) via `image 0.25` with strict file size
/// and pixel dimension caps, returning premultiplied RGBA8 (top-down row-major).
///
/// When compositing into a CAD WCS quad (`RasterQuadSpec`), map top-down raster coordinates `(ix, iy)`
/// via `top_left = origin + v_vec * (height as f64)`, `dx = u_vec`, `dy = -v_vec`.
pub fn decode_raster_image_safe(path: &Path) -> Result<DecodedRasterImage, String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("failed to stat raster image {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("raster image path is not a file: {}", path.display()));
    }
    if meta.len() == 0 {
        return Err(format!("raster image file is empty: {}", path.display()));
    }
    if meta.len() > MAX_RASTER_FILE_BYTES {
        return Err(format!(
            "raster image {} exceeds MAX_RASTER_FILE_BYTES ({} > {})",
            path.display(),
            meta.len(),
            MAX_RASTER_FILE_BYTES
        ));
    }

    let file = File::open(path)
        .map_err(|e| format!("failed to open raster image {}: {e}", path.display()))?;
    let cap_hint = meta.len().min(MAX_RASTER_FILE_BYTES) as usize;
    let _input = crate::memory_budget::reserve("raster input", cap_hint)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(cap_hint).map_err(|e| format!("ResourceLimitExceeded: raster input: {e}"))?;
    file.take(MAX_RASTER_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed to read raster image {}: {e}", path.display()))?;

    if (bytes.len() as u64) > MAX_RASTER_FILE_BYTES {
        return Err(format!(
            "raster image {} exceeded MAX_RASTER_FILE_BYTES during read",
            path.display()
        ));
    }
    decode_raster_image_from_bytes(&bytes, path.to_path_buf(), Some(path))
}

/// Safely decode in-memory raster image bytes (PNG/JPEG/BMP/TIFF/WebP, or headerless Windows DIB)
/// into premultiplied RGBA8 (top-down row-major).
pub fn decode_raster_image_from_bytes(
    raw_bytes: &[u8],
    source_label: PathBuf,
    ext_hint_path: Option<&Path>,
) -> Result<DecodedRasterImage, String> {
    if raw_bytes.is_empty() {
        return Err(format!("raster image bytes empty for {}", source_label.display()));
    }
    if (raw_bytes.len() as u64) > MAX_RASTER_FILE_BYTES {
        return Err(format!(
            "raster image {} exceeds MAX_RASTER_FILE_BYTES ({} > {})",
            source_label.display(),
            raw_bytes.len(),
            MAX_RASTER_FILE_BYTES
        ));
    }

    let _copy = crate::memory_budget::reserve("raster source copy", raw_bytes.len())?;
    // Wrap headerless Windows BITMAPINFOHEADER / BITMAPCOREHEADER DIBs in a 14-byte BMP file header
    let _wrapped_bmp_storage: Vec<u8>;
    let bytes: &[u8] = if !raw_bytes.starts_with(b"BM")
        && raw_bytes.len() >= 40
        && matches!(
            u32::from_le_bytes([raw_bytes[0], raw_bytes[1], raw_bytes[2], raw_bytes[3]]),
            40 | 52 | 56 | 108 | 124
        ) {
        let total_size = 14usize.saturating_add(raw_bytes.len()) as u32;
        let hdr_sz = u32::from_le_bytes([raw_bytes[0], raw_bytes[1], raw_bytes[2], raw_bytes[3]]);
        let bpp = u16::from_le_bytes([raw_bytes[14], raw_bytes[15]]);
        let clr_used = u32::from_le_bytes([raw_bytes[32], raw_bytes[33], raw_bytes[34], raw_bytes[35]]);
        let palette_entries = if clr_used > 0 {
            clr_used
        } else if bpp <= 8 {
            1u32 << bpp
        } else {
            0
        };
        let off_bits = 14u32.saturating_add(hdr_sz).saturating_add(palette_entries.saturating_mul(4));
        let mut buf = Vec::with_capacity(14 + raw_bytes.len());
        buf.extend_from_slice(b"BM");
        buf.extend_from_slice(&total_size.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&off_bits.to_le_bytes());
        buf.extend_from_slice(raw_bytes);
        _wrapped_bmp_storage = buf;
        &_wrapped_bmp_storage
    } else {
        raw_bytes
    };

    let guessed = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("failed to probe image format for {}: {e}", source_label.display()))?;

    let format = match guessed.format() {
        Some(fmt) => fmt,
        None => {
            if let Some(p) = ext_hint_path {
                ImageFormat::from_path(p).map_err(|e| {
                    format!("unable to detect image format for {}: {e}", source_label.display())
                })?
            } else {
                return Err(format!(
                    "unable to detect image format for {}",
                    source_label.display()
                ));
            }
        }
    };

    if !matches!(
        format,
        ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::Bmp
            | ImageFormat::Tiff
            | ImageFormat::WebP
    ) {
        return Err(format!(
            "unsupported raster image format {format:?} for {}",
            source_label.display()
        ));
    }

    let mut dim_reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_RASTER_DIM);
    limits.max_image_height = Some(MAX_RASTER_DIM);
    limits.max_alloc = Some(MAX_RASTER_PIXELS.saturating_mul(8));
    dim_reader.limits(limits.clone());

    let (w, h) = dim_reader
        .into_dimensions()
        .map_err(|e| format!("failed to read dimensions for {}: {e}", source_label.display()))?;
    let total_pixels = (w as u64).saturating_mul(h as u64);
    if w == 0 || h == 0 || total_pixels > MAX_RASTER_PIXELS {
        return Err(format!(
            "raster image {} dimensions {}x{} ({} px) violate cap {}",
            source_label.display(),
            w,
            h,
            total_pixels,
            MAX_RASTER_PIXELS
        ));
    }

    // Up to four 32-bit channels plus the converted RGBA8 bitmap.
    let _pixels = crate::memory_budget::reserve("raster decode", (total_pixels as usize).saturating_mul(20))?;
    let mut dec_reader = ImageReader::with_format(Cursor::new(bytes), format);
    dec_reader.limits(limits);
    let dyn_img = dec_reader
        .decode()
        .map_err(|e| format!("failed to decode raster image {}: {e}", source_label.display()))?;

    let rgba = dyn_img.into_rgba8();
    let (actual_w, actual_h) = rgba.dimensions();
    let actual_pixels = (actual_w as u64).saturating_mul(actual_h as u64);
    if actual_w == 0 || actual_h == 0 || actual_pixels > MAX_RASTER_PIXELS {
        return Err(format!(
            "decoded raster image {} dimensions {}x{} exceed cap {}",
            source_label.display(),
            actual_w,
            actual_h,
            MAX_RASTER_PIXELS
        ));
    }

    let mut buf = rgba.into_raw();
    // Premultiply RGBA8 for tiny_skia::Pixmap compatibility (r,g,b <= a invariant).
    for px in buf.chunks_exact_mut(4) {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            let a16 = a as u16;
            px[0] = ((px[0] as u16 * a16 + 127) / 255) as u8;
            px[1] = ((px[1] as u16 * a16 + 127) / 255) as u8;
            px[2] = ((px[2] as u16 * a16 + 127) / 255) as u8;
        }
    }

    let raw_jpeg = if format == ImageFormat::Jpeg {
        Some(Arc::new(bytes.to_vec()))
    } else {
        None
    };

    Ok(DecodedRasterImage {
        width: actual_w,
        height: actual_h,
        rgba_premul: buf,
        raw_jpeg,
        source_path: source_label,
    })
}

fn strip_closing_dup(pts: &mut Vec<[f64; 2]>) {
    if pts.len() >= 3 {
        if let (Some(first), Some(last)) = (pts.first().copied(), pts.last().copied()) {
            if (first[0] - last[0]).hypot(first[1] - last[1]) < 1e-9 {
                pts.pop();
            }
        }
    }
}

fn polygon_abs_area(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let n = pts.len();
    let mut sum = 0.0;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum.abs()
}

fn sample_spline_2d(sp: &acadrust::entities::Spline) -> Vec<[f64; 2]> {
    let Ok(trace) = crate::curves::trace_spline(sp, |p| p) else {
        return Vec::new();
    };
    let parts: Vec<(Vec<[f64; 2]>, f64)> = trace
        .parts
        .into_iter()
        .filter_map(|part| {
            let pts: Vec<[f64; 2]> = part
                .points
                .into_iter()
                .filter(|p| p.x.is_finite() && p.y.is_finite())
                .map(|p| [p.x, p.y])
                .collect();
            (pts.len() >= 2).then_some((pts, part.length_xy))
        })
        .collect();
    if parts.is_empty() {
        return Vec::new();
    }
    if parts.len() == 1 {
        let Some((mut out, _)) = parts.into_iter().next() else {
            return Vec::new();
        };
        strip_closing_dup(&mut out);
        return out;
    }
    // Check whether multi-part pen-up segments form a continuous corner-split chain.
    let is_chain = parts.windows(2).all(|w| {
        match (w[0].0.last().copied(), w[1].0.first().copied()) {
            (Some(a), Some(b)) => (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6,
            _ => false,
        }
    });
    if is_chain {
        let mut merged: Vec<[f64; 2]> = Vec::new();
        for (pts, _) in parts {
            for p in pts {
                let is_dup = merged
                    .last()
                    .is_some_and(|prev| (prev[0] - p[0]).hypot(prev[1] - p[1]) < 1e-9);
                if !is_dup {
                    merged.push(p);
                }
            }
        }
        strip_closing_dup(&mut merged);
        return merged;
    }
    // Disjoint pen-up parts: pick the dominant closed/polygonal contour (largest enclosed area,
    // breaking ties by arc length) instead of silently dropping the entire viewport clip.
    let mut best: Option<(bool, f64, f64, Vec<[f64; 2]>)> = None;
    for (pts, length_xy) in &parts {
        let is_closed = match (pts.first().copied(), pts.last().copied()) {
            (Some(a), Some(b)) => (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6,
            _ => false,
        };
        let mut cand = pts.clone();
        strip_closing_dup(&mut cand);
        if cand.len() < 3 {
            continue;
        }
        let area = polygon_abs_area(&cand);
        let len = if length_xy.is_finite() { *length_xy } else { 0.0 };
        let replace = match &best {
            None => true,
            Some((best_closed, best_area, best_len, _)) => {
                (is_closed, area > 1e-12) > (*best_closed, *best_area > 1e-12)
                    || ((is_closed == *best_closed && (area > 1e-12) == (*best_area > 1e-12))
                        && (area > *best_area + 1e-12
                            || ((area - *best_area).abs() <= 1e-12 && len > *best_len)))
            }
        };
        if replace {
            best = Some((is_closed, area, len, cand));
        }
    }
    if let Some((_, _, _, pts)) = best {
        return pts;
    }
    // Fallback when individual disjoint parts each have < 3 points: merge valid contour vertices.
    let mut merged: Vec<[f64; 2]> = Vec::new();
    for (pts, _) in parts {
        for p in pts {
            let is_dup = merged
                .last()
                .is_some_and(|prev| (prev[0] - p[0]).hypot(prev[1] - p[1]) < 1e-9);
            if !is_dup {
                merged.push(p);
            }
        }
    }
    strip_closing_dup(&mut merged);
    merged
}

/// Extract non-rectangular PaperSpace `Viewport` clip polygon from `vp.clip_boundary_handle`
/// (supporting `LwPolyline` with bulge arcs, `Polyline2D`, `Circle`, `Ellipse`, `Spline`).
/// Returns `None` for plain rectangular viewports (`clip_boundary_handle.is_null()`).
pub fn extract_viewport_clip_polygon(doc: &CadDocument, vp: &Viewport) -> Option<Vec<[f64; 2]>> {
    if vp.clip_boundary_handle.is_null() {
        return None;
    }
    let entity = doc.get_entity(vp.clip_boundary_handle)?;
    let pts: Vec<[f64; 2]> = match entity {
        EntityType::LwPolyline(lp) => {
            crate::curves::viewport_bulge_poly(
                lp.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                lp.is_closed, lp.elevation, lp.normal,
            )
        }
        EntityType::Polyline2D(pl) => {
            crate::curves::viewport_bulge_poly(
                pl.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                pl.flags.is_closed(), pl.elevation, pl.normal,
            )
        }
        EntityType::Circle(ci) => {
            if !ci.radius.is_finite() || ci.radius <= 1e-9 {
                return None;
            }
            // 128 segments keeps inscribed-polygon area error <= 0.04% (< 1e-3 relative tolerance).
            let arc = cad_kernel::transform::Mat4::IDENTITY.project_circle(
                ci.center,
                ci.radius,
                ci.normal,
                0.0,
                TAU,
            )?;
            arc.sample(cad_kernel::curves::ArcStepPolicy::Fixed(128), false)
        }
        EntityType::Ellipse(el) => {
            let a = el.major_axis_length();
            let b = el.minor_axis_length();
            if !a.is_finite() || !b.is_finite() || a <= 1e-9 || b.abs() <= 1e-9 {
                return None;
            }
            let arc = cad_kernel::transform::Mat4::IDENTITY.project_ellipse(el)?;
            let is_full = arc.full();
            let policy = if is_full {
                cad_kernel::curves::ArcStepPolicy::Fixed(128)
            } else {
                cad_kernel::curves::ArcStepPolicy::MaxAngle {
                    rad: PI / 48.0,
                    min: 16,
                    max: 128,
                }
            };
            arc.sample(policy, !is_full)
        }
        EntityType::Spline(sp) => sample_spline_2d(sp),
        EntityType::Polyline(pl) => pl
            .vertices
            .iter()
            .filter(|v| v.location.x.is_finite() && v.location.y.is_finite())
            .map(|v| [v.location.x, v.location.y])
            .collect(),
        EntityType::Polyline3D(pl) => pl
            .vertices
            .iter()
            .filter(|v| v.position.x.is_finite() && v.position.y.is_finite())
            .map(|v| [v.position.x, v.position.y])
            .collect(),
        _ => return None,
    };

    if pts.len() >= 3 {
        Some(pts)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Circle, Ellipse, LwPolyline, LwVertex, Spline};
    use acadrust::objects::ImageDefinition;
    use acadrust::types::{Handle, Vector2, Vector3};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "cadpeek_raster_vpclip_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_decode_temp_png_and_premul_top_down() {
        let dir = unique_temp_dir("png_ok");
        let img_path = dir.join("sample.png");
        // 2x2 RGBA PNG:
        // top row: (255, 0, 0, 255), (0, 255, 0, 128)
        // bot row: (0, 0, 255, 0),   (200, 100, 50, 255)
        let raw = vec![
            255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 0, 200, 100, 50, 255,
        ];
        let buf = image::RgbaImage::from_raw(2, 2, raw).unwrap();
        buf.save(&img_path).unwrap();

        let decoded = decode_raster_image_safe(&img_path).unwrap();
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);
        assert_eq!(decoded.rgba_premul.len(), 16);
        // Pixel (0, 0) top-left opaque red
        assert_eq!(&decoded.rgba_premul[0..4], &[255, 0, 0, 255]);
        // Pixel (1, 0) top-right green with alpha=128 -> premul g=128
        assert_eq!(&decoded.rgba_premul[4..8], &[0, 128, 0, 128]);
        // Pixel (0, 1) bottom-left transparent -> zeroed RGB
        assert_eq!(&decoded.rgba_premul[8..12], &[0, 0, 0, 0]);
        // Pixel (1, 1) bottom-right opaque
        assert_eq!(&decoded.rgba_premul[12..16], &[200, 100, 50, 255]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_decode_rejects_oversized_pixel_cap_via_header() {
        let dir = unique_temp_dir("bomb");
        let img_path = dir.join("huge_header.png");
        // Craft a minimal valid PNG IHDR claiming 10000 x 10000 (= 100_000_000 px > MAX_RASTER_PIXELS)
        // without needing to allocate 100M pixels.
        let mut png = Vec::new();
        png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]); // PNG signature
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&10_000u32.to_be_bytes());
        ihdr.extend_from_slice(&10_000u32.to_be_bytes());
        ihdr.push(8); // bit depth
        ihdr.push(6); // color type RGBA
        ihdr.push(0);
        ihdr.push(0);
        ihdr.push(0);
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(&ihdr);
        png.extend_from_slice(&0u32.to_be_bytes()); // dummy CRC (dimensions checked before IDAT)
        fs::write(&img_path, &png).unwrap();

        let err = decode_raster_image_safe(&img_path).unwrap_err();
        assert!(
            err.contains("MAX_RASTER_PIXELS") || err.contains("dimensions") || err.contains("cap"),
            "unexpected error: {err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_build_raster_quad_spec_with_imagedef_and_clip() {
        let dir = unique_temp_dir("quad");
        let img_path = dir.join("plan.png");
        let buf = image::RgbaImage::from_pixel(10, 20, image::Rgba([255, 255, 255, 255]));
        buf.save(&img_path).unwrap();

        let parent_dwg = dir.join("sheet.dwg");
        let mut doc = CadDocument::new();
        let def_handle = Handle::new(0x500);
        let mut def = ImageDefinition::with_dimensions("plan.png", 10, 20);
        def.handle = def_handle;
        doc.objects
            .insert(def_handle, ObjectType::ImageDefinition(def));

        let mut img = RasterImage::new("", Vector3::new(100.0, 200.0, 0.0), 10.0, 20.0);
        img.definition_handle = Some(def_handle);
        img.fade = 50;
        img.set_clip_rect(Vector2::new(-0.5, -0.5), Vector2::new(9.5, 19.5));
        img.clip_boundary.clip_mode = ClipMode::Inside;

        let spec = build_raster_quad_spec(
            &doc,
            &img,
            &parent_dwg,
            [2.0, 0.0, 0.0, 2.0, 10.0, 20.0],
            200,
        )
        .expect("quad spec");

        assert_eq!(spec.pixel_size, [10, 20]);
        assert!((spec.origin[0] - 210.0).abs() < 1e-9);
        assert!((spec.origin[1] - 420.0).abs() < 1e-9);
        assert!((spec.u_vec[0] - 2.0).abs() < 1e-9);
        assert!((spec.v_vec[1] - 2.0).abs() < 1e-9);
        assert!(spec.clip_inverted);
        assert_eq!(spec.alpha, 100);
        let clip = spec.clip_polygon.expect("clip polygon");
        assert_eq!(clip.len(), 4);
        // Full image bounds in world coords: [210..230] x [420..460]
        let min_x = clip.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
        let max_x = clip.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
        let min_y = clip.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
        let max_y = clip.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
        assert!((min_x - 210.0).abs() < 1e-6);
        assert!((max_x - 230.0).abs() < 1e-6);
        assert!((min_y - 420.0).abs() < 1e-6);
        assert!((max_y - 460.0).abs() < 1e-6);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_extract_viewport_clip_polygon_lwpoly_bulge_and_circle() {
        let mut doc = CadDocument::new();

        // Rectangular VP -> None
        let rect_vp = Viewport::new();
        assert!(extract_viewport_clip_polygon(&doc, &rect_vp).is_none());

        // 2-vertex closed LwPolyline with semicircle bulges (circle of radius 10 centered at (10, 0))
        let mut lp = LwPolyline::new();
        lp.is_closed = true;
        lp.vertices.push(LwVertex::with_bulge(Vector2::new(0.0, 0.0), 1.0));
        lp.vertices.push(LwVertex::with_bulge(Vector2::new(20.0, 0.0), 1.0));
        let lp_h = doc.add_entity(EntityType::LwPolyline(lp)).unwrap();

        let mut vp_poly = Viewport::new();
        vp_poly.clip_boundary_handle = lp_h;
        let poly_pts = extract_viewport_clip_polygon(&doc, &vp_poly).expect("bulge poly clip");
        assert!(poly_pts.len() >= 16, "expected arc tessellation, got {}", poly_pts.len());
        for p in &poly_pts {
            let r = (p[0] - 10.0).hypot(p[1]);
            assert!((r - 10.0).abs() < 1e-6, "point {p:?} off circle r={r}");
        }

        // Circle VPCLIP
        let ci = Circle::from_coords(50.0, 60.0, 0.0, 25.0);
        let ci_h = doc.add_entity(EntityType::Circle(ci)).unwrap();
        let mut vp_ci = Viewport::new();
        vp_ci.clip_boundary_handle = ci_h;
        let ci_pts = extract_viewport_clip_polygon(&doc, &vp_ci).expect("circle clip");
        assert_eq!(ci_pts.len(), 128);
        assert!(((ci_pts[0][0] - 50.0).hypot(ci_pts[0][1] - 60.0) - 25.0).abs() < 1e-6);

        // Ellipse VPCLIP
        let el = Ellipse::from_center_axes(Vector3::ZERO, Vector3::new(20.0, 0.0, 0.0), 0.5);
        let el_h = doc.add_entity(EntityType::Ellipse(el)).unwrap();
        let mut vp_el = Viewport::new();
        vp_el.clip_boundary_handle = el_h;
        let el_pts = extract_viewport_clip_polygon(&doc, &vp_el).expect("ellipse clip");
        assert_eq!(el_pts.len(), 128);

        // Spline VPCLIP
        let sp = Spline::from_fit_points(vec![
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(10.0, 5.0, 0.0),
            Vector3::new(20.0, 0.0, 0.0),
            Vector3::new(10.0, -5.0, 0.0),
        ]);
        let sp_h = doc.add_entity(EntityType::Spline(sp)).unwrap();
        let mut vp_sp = Viewport::new();
        vp_sp.clip_boundary_handle = sp_h;
        let sp_pts = extract_viewport_clip_polygon(&doc, &vp_sp).expect("spline clip");
        assert!(sp_pts.len() >= 4);
    }

    #[test]
    fn test_extract_viewport_clip_polygon_multipart_penup_spline_b2() {
        let mut doc = CadDocument::new();

        // Case 1: Disjoint pen-up spline (degree 1, knot multiplicity d+1 = 2 at break)
        // Part 0 = closed 100x80 rectangle (area 8000), Part 1 = detached tiny stub.
        let mut sp_disjoint = Spline::from_control_points(
            1,
            vec![
                Vector3::new(0.0, 0.0, 0.0),
                Vector3::new(100.0, 0.0, 0.0),
                Vector3::new(100.0, 80.0, 0.0),
                Vector3::new(0.0, 80.0, 0.0),
                Vector3::new(0.0, 0.0, 0.0),
                Vector3::new(500.0, 500.0, 0.0),
                Vector3::new(510.0, 500.0, 0.0),
            ],
        );
        sp_disjoint.knots = vec![0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 4.0, 5.0, 5.0];
        let h1 = doc.add_entity(EntityType::Spline(sp_disjoint)).unwrap();
        let mut vp1 = Viewport::new();
        vp1.clip_boundary_handle = h1;
        let pts1 = extract_viewport_clip_polygon(&doc, &vp1)
            .expect("multi-part pen-up spline must not silently drop viewport clip");
        assert_eq!(pts1.len(), 4, "must retain dominant 4-corner clip loop");
        assert!((polygon_abs_area(&pts1) - 8000.0).abs() < 1e-6);

        // Case 2: Corner-split connected multi-part spline forming a closed 40x20 rectangle
        // via repeated degree+1 knots between adjacent sides.
        let mut sp_chain = Spline::from_control_points(
            1,
            vec![
                Vector3::new(0.0, 0.0, 0.0),
                Vector3::new(40.0, 0.0, 0.0),
                Vector3::new(40.0, 0.0, 0.0),
                Vector3::new(40.0, 20.0, 0.0),
                Vector3::new(40.0, 20.0, 0.0),
                Vector3::new(0.0, 20.0, 0.0),
                Vector3::new(0.0, 20.0, 0.0),
                Vector3::new(0.0, 0.0, 0.0),
            ],
        );
        sp_chain.knots = vec![0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0];
        let h2 = doc.add_entity(EntityType::Spline(sp_chain)).unwrap();
        let mut vp2 = Viewport::new();
        vp2.clip_boundary_handle = h2;
        let pts2 = extract_viewport_clip_polygon(&doc, &vp2)
            .expect("corner-split connected spline must merge into closed clip polygon");
        assert_eq!(pts2.len(), 4);
        assert!((polygon_abs_area(&pts2) - 800.0).abs() < 1e-6);
    }
}
