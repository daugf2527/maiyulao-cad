//! `PDFIMPORT`-style sidecar PNG extraction and `IMAGE`/`IMAGEDEF`/`IMAGEDEF_REACTOR` attachment
//! for vector PDF materialization (`cad.importPdf`).
//!
//! Pure kernel module (zero domain imports, deterministic `xxh3_128` content-addressed filenames,
//! relative forward-slash `IMAGEDEF` paths, and `MAX_RASTER_PIXELS` decompression safety caps).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use acadrust::entities::raster_image::{ClipBoundary, ImageDisplayFlags, RasterImage};
use acadrust::objects::{
    Dictionary, ImageDefinition, ImageDefinitionReactor, ObjectType, SortEntitiesTable,
};
use acadrust::{CadDocument, EntityType, Handle, Vector2, Vector3};
use hayro_interpret::kurbo::{Affine, Point, Rect};
use hayro_interpret::Image;
use image::{ImageFormat, RgbaImage};
use xxhash_rust::xxh3::xxh3_128;

use crate::error_classify::CadError;
use crate::rich_ir::raster_vpclip::{
    premultiply_rgba, DecodedRasterImage, MAX_RASTER_FILE_BYTES, MAX_RASTER_PIXELS,
};

/// Image export mode for `cad.importPdf`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PdfImageMode {
    /// Export embedded PDF raster images as deduplicated sidecar PNGs linked via `IMAGEDEF`.
    Sidecar,
    /// Skip exporting embedded raster images and report `skipped_raster_images`.
    Skip,
}

/// Decoded RGBA8 raster image captured during PDF page interpretation.
#[derive(Debug, Clone)]
pub(crate) struct RawRasterImage {
    pub hash_hex: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Maps decoded top-down pixel coordinates `[0, width] x [0, height]` into paper-space mm.
    pub transform: Affine,
    pub clip_rect: Option<Rect>,
    pub layer: String,
    pub stream_seq: usize,
}

/// Summary of sidecar raster image attachment during `cad.importPdf`.
#[derive(Debug, Clone, Default)]
pub(crate) struct PdfImageExportReport {
    pub exported_images: usize,
    pub unique_files: usize,
    pub skipped_images: usize,
    pub sidecar_dir: Option<String>,
}

pub(crate) fn image_key(w: u32, h: u32, hash_hex: &str) -> PathBuf {
    PathBuf::from(format!("{PAGE_IMAGE}{w}x{h}:{hash_hex}"))
}

fn seen_has_dims(seen: &HashSet<PathBuf>, w: u32, h: u32) -> bool {
    let prefix = format!("{PAGE_IMAGE}{w}x{h}:");
    seen.iter().any(|k| k.as_os_str().to_string_lossy().starts_with(&prefix))
}

/// Decode a `hayro-interpret` `Image` into a bounded RGBA8 buffer, enforcing `remaining` bytes
/// (allowing exact content matches in `seen` without double-charging) and reserving from
/// `memory_budget` *before* decoding/allocating the RGBA8 buffer so multi-image PDF pages cannot
/// spike memory past the layout cap.
pub(crate) fn extract_raw_raster_image_budgeted(
    image: Image<'_, '_>,
    transform: Affine,
    clip_rect: Option<Rect>,
    layer: String,
    budget: Option<(usize, &HashSet<PathBuf>)>,
) -> Option<(RawRasterImage, cad_runtime::memory_budget::Reservation<'static>, bool)> {
    let Image::Raster(raster) = image else {
        return None;
    };
    let orig_w = raster.width();
    let orig_h = raster.height();
    if orig_w == 0 || orig_h == 0 {
        return None;
    }
    let orig_px = (orig_w as u64).saturating_mul(orig_h as u64);
    if orig_px > MAX_RASTER_PIXELS {
        return None;
    }
    let orig_bytes = usize::try_from(orig_px.saturating_mul(4)).ok()?;
    if budget.is_some_and(|(cap, seen)| orig_bytes > cap && !seen_has_dims(seen, orig_w, orig_h)) {
        return None;
    }

    let mut extracted: Option<(u32, u32, Vec<u8>, cad_runtime::memory_budget::Reservation<'static>)> =
        None;
    raster.with_rgba(
        |img_data, alpha_opt| {
            let w = img_data.width();
            let h = img_data.height();
            let px_count = (w as u64).saturating_mul(h as u64);
            if w == 0 || h == 0 || px_count > MAX_RASTER_PIXELS {
                return;
            }
            let total_bytes = (px_count as usize).saturating_mul(4);
            if (total_bytes as u64) > MAX_RASTER_FILE_BYTES.saturating_mul(4) {
                return;
            }
            if budget.is_some_and(|(cap, seen)| total_bytes > cap && !seen_has_dims(seen, w, h)) {
                return;
            }
            let Ok(reservation) =
                cad_runtime::memory_budget::reserve_typed("pdf_image_rgba", total_bytes)
            else {
                return;
            };
            let alpha_slice = alpha_opt
                .filter(|a| a.width == w && a.height == h && a.data.len() == px_count as usize)
                .map(|a| a.data);
            let mut rgba = Vec::with_capacity(total_bytes);
            match img_data {
                hayro_interpret::ImageData::Rgb(rgb) => {
                    if rgb.data.len() != (px_count as usize).saturating_mul(3) {
                        return;
                    }
                    for (i, chunk) in rgb.data.chunks_exact(3).enumerate() {
                        let a = alpha_slice.as_ref().map_or(255, |ad| ad[i]);
                        rgba.extend_from_slice(&[chunk[0], chunk[1], chunk[2], a]);
                    }
                }
                hayro_interpret::ImageData::Luma(luma) => {
                    if luma.data.len() != px_count as usize {
                        return;
                    }
                    for (i, &g) in luma.data.iter().enumerate() {
                        let a = alpha_slice.as_ref().map_or(255, |ad| ad[i]);
                        rgba.extend_from_slice(&[g, g, g, a]);
                    }
                }
            }
            extracted = Some((w, h, rgba, reservation));
        },
        None,
    );

    let (w, h, rgba, reservation) = extracted?;
    let sx_scale = (orig_w as f64) / (w as f64);
    let sy_scale = (orig_h as f64) / (h as f64);
    let eff_transform = transform * Affine::scale_non_uniform(sx_scale, sy_scale);
    let hash_val = xxh3_128(&rgba);
    let hash_hex = format!("{hash_val:032x}");
    let key = image_key(w, h, &hash_hex);
    let already_seen = budget.is_some_and(|(_, seen)| seen.contains(&key));
    if let Some((cap, _)) = budget {
        if !already_seen && rgba.len() > cap {
            return None;
        }
    }
    Some((
        RawRasterImage {
            hash_hex,
            width: w,
            height: h,
            rgba,
            transform: eff_transform,
            clip_rect,
            layer,
            stream_seq: 0,
        },
        reservation,
        already_seen,
    ))
}

fn ensure_image_dict(doc: &mut CadDocument) -> Result<Handle, CadError> {
    doc.classes.update_defaults();
    let root_handle = doc.header.named_objects_dict_handle;
    if let Some(ObjectType::Dictionary(root)) = doc.objects.get(&root_handle) {
        if let Some(existing) = root.get("ACAD_IMAGE_DICT") {
            if matches!(doc.objects.get(&existing), Some(ObjectType::Dictionary(_))) {
                return Ok(existing);
            }
        }
    }
    let dict_handle = doc.allocate_handle();
    let mut dict = Dictionary::new();
    dict.handle = dict_handle;
    dict.owner = root_handle;
    doc.objects
        .insert(dict_handle, ObjectType::Dictionary(dict));
    if let Some(root) = doc.named_objects_dictionary_mut() {
        root.remove("ACAD_IMAGE_DICT");
        root.add_entry("ACAD_IMAGE_DICT", dict_handle);
    }
    Ok(dict_handle)
}

fn compute_wcs_image_frame(ri: &RawRasterImage, coord_scale: f64) -> Option<(Vector3, Vector3, Vector3)> {
    let tl = ri.transform * Point::new(0.0, 0.0);
    let p_dx = ri.transform * Point::new(1.0, 0.0);
    let p_dy = ri.transform * Point::new(0.0, 1.0);
    let dx_x = p_dx.x - tl.x;
    let dx_y = p_dx.y - tl.y;
    let dy_x = p_dy.x - tl.x;
    let dy_y = p_dy.y - tl.y;
    let h = ri.height as f64;
    let origin = Vector3::new(
        (tl.x + dy_x * h) * coord_scale,
        (tl.y + dy_y * h) * coord_scale,
        0.0,
    );
    let u_vec = Vector3::new(dx_x * coord_scale, dx_y * coord_scale, 0.0);
    let v_vec = Vector3::new(-dy_x * coord_scale, -dy_y * coord_scale, 0.0);
    let vals = [origin.x, origin.y, u_vec.x, u_vec.y, v_vec.x, v_vec.y];
    if !vals.iter().all(|v| v.is_finite()) {
        return None;
    }
    if u_vec.x.hypot(u_vec.y) <= 1e-12 || v_vec.x.hypot(v_vec.y) <= 1e-12 {
        return None;
    }
    Some((origin, u_vec, v_vec))
}

fn compute_optional_clip_boundary(ri: &RawRasterImage) -> Option<ClipBoundary> {
    let clip = ri.clip_rect?;
    let w = ri.width as f64;
    let h = ri.height as f64;
    let img_corners_world = [
        ri.transform * Point::new(0.0, 0.0),
        ri.transform * Point::new(w, 0.0),
        ri.transform * Point::new(w, h),
        ri.transform * Point::new(0.0, h),
    ];
    let img_span = (img_corners_world[2].x - img_corners_world[0].x)
        .hypot(img_corners_world[2].y - img_corners_world[0].y)
        .max(
            (img_corners_world[3].x - img_corners_world[1].x)
                .hypot(img_corners_world[3].y - img_corners_world[1].y),
        );
    let eps = if img_span.is_finite() && img_span > 0.0 {
        img_span * 1e-6
    } else {
        0.0
    };
    let clip_covers_image = img_corners_world.iter().all(|p| {
        p.x >= clip.x0 - eps && p.x <= clip.x1 + eps && p.y >= clip.y0 - eps && p.y <= clip.y1 + eps
    });
    if clip_covers_image {
        return None;
    }
    let det = {
        let [a, b, c, d, _, _] = ri.transform.as_coeffs();
        a * d - b * c
    };
    if !det.is_finite() || det.abs() <= 1e-18 {
        return None;
    }
    let inv = ri.transform.inverse();
    let clip_corners_px: Vec<[f64; 2]> = [
        Point::new(clip.x0, clip.y0),
        Point::new(clip.x1, clip.y0),
        Point::new(clip.x1, clip.y1),
        Point::new(clip.x0, clip.y1),
    ]
    .into_iter()
    .map(|cw| {
        let lp = inv * cw;
        [lp.x, lp.y]
    })
    .collect();
    let clipped = crate::pdf_guard::clip_polygon_rect(
        &clip_corners_px,
        Rect::new(0.0, 0.0, w, h),
    );
    if clipped.len() < 3 {
        return None;
    }
    let area2: f64 = (0..clipped.len())
        .map(|i| {
            let a = clipped[i];
            let b = clipped[(i + 1) % clipped.len()];
            a[0] * b[1] - b[0] * a[1]
        })
        .sum::<f64>()
        .abs();
    if area2 <= 1e-3 {
        return None;
    }
    let px_pts = clipped
        .into_iter()
        .map(|p| Vector2::new((p[0] - 0.5).clamp(-0.5, w - 0.5), (p[1] - 0.5).clamp(-0.5, h - 0.5)))
        .collect();
    Some(ClipBoundary::polygonal(px_pts))
}

fn write_sidecar_png(dir: &Path, file_name: &str, ri: &RawRasterImage) -> Result<PathBuf, CadError> {
    std::fs::create_dir_all(dir)
        .map_err(|e| CadError::runtime(format!("Failed to create image sidecar dir {}: {e}", dir.display())))?;
    let abs_path = dir.join(file_name);
    if !abs_path.exists() {
        let img = RgbaImage::from_raw(ri.width, ri.height, ri.rgba.clone()).ok_or_else(|| {
            CadError::runtime(format!("Invalid RGBA buffer for image {}", ri.hash_hex))
        })?;
        img.save_with_format(&abs_path, ImageFormat::Png).map_err(|e| {
            CadError::runtime(format!("Failed to write sidecar PNG {}: {e}", abs_path.display()))
        })?;
    }
    Ok(abs_path)
}

/// Record an `ACAD_SORTENTS` table on `*Model_Space` preserving exact PDF stream painter's order
/// across paths, texts, and sidecar `IMAGE`s (with valid `owner_handle = dic_h` for CAD `AUDIT`).
fn attach_sort_order_by_stream_seq(doc: &mut CadDocument, mut entries: Vec<(Handle, usize)>) {
    if entries.is_empty() {
        return;
    }
    let Some((ms_handle, ms_entities)) = doc
        .block_records
        .get("*Model_Space")
        .map(|b| (b.handle, b.entity_handles.clone()))
    else {
        return;
    };
    let live: HashSet<Handle> = ms_entities
        .into_iter()
        .filter(|&h| doc.get_entity(h).is_some())
        .collect();
    if live.is_empty() {
        return;
    }
    entries.sort_by_key(|&(_, seq)| seq);
    let mut seen: HashSet<Handle> = HashSet::with_capacity(live.len());
    let mut ordered_handles: Vec<Handle> = Vec::with_capacity(live.len());
    for (h, _) in entries {
        if live.contains(&h) && seen.insert(h) {
            ordered_handles.push(h);
        }
    }
    if let Some(ms) = doc.block_records.get("*Model_Space") {
        for &h in &ms.entity_handles {
            if live.contains(&h) && seen.insert(h) {
                ordered_handles.push(h);
            }
        }
    }
    if ordered_handles.is_empty() {
        return;
    }
    let existing_xdict = doc.objects.iter().find_map(|(&h, obj)| match obj {
        ObjectType::Dictionary(d) if d.owner == ms_handle => Some(h),
        _ => None,
    });
    let dic_h = match existing_xdict {
        Some(h) => h,
        None => {
            let h = doc.allocate_handle();
            let mut dic = Dictionary::new();
            dic.handle = h;
            dic.owner = ms_handle;
            dic.hard_owner = true;
            doc.objects.insert(h, ObjectType::Dictionary(dic));
            h
        }
    };
    let mut sort_keys = ordered_handles.clone();
    sort_keys.sort_unstable();
    let st_h = doc.allocate_handle();
    let mut st = SortEntitiesTable::for_block(ms_handle);
    st.handle = st_h;
    st.owner_handle = dic_h;
    for (&entity_h, sort_key) in ordered_handles.iter().zip(sort_keys) {
        st.add_entry(entity_h, sort_key);
    }
    doc.objects
        .insert(st_h, ObjectType::SortEntitiesTable(st));
    if let Some(ObjectType::Dictionary(dic)) = doc.objects.get_mut(&dic_h) {
        dic.remove("ACAD_SORTENTS");
        dic.add_entry("ACAD_SORTENTS", st_h);
    }
}

fn placed_image(
    ri: &RawRasterImage,
    file: &str,
    (origin, u_vec, v_vec): (Vector3, Vector3, Vector3),
) -> RasterImage {
    let mut image = RasterImage::new(file, origin, ri.width as f64, ri.height as f64);
    image.u_vector = u_vec;
    image.v_vector = v_vec;
    image.common.layer = ri.layer.clone();
    image.flags = ImageDisplayFlags::SHOW_IMAGE | ImageDisplayFlags::SHOW_NOT_ALIGNED;
    if let Some(boundary) = compute_optional_clip_boundary(ri) {
        image.clip_boundary = boundary;
        image.clipping_enabled = true;
        image.flags |= ImageDisplayFlags::USE_CLIPPING_BOUNDARY;
    }
    image
}

/// Start of the names of images that exist only in memory.
pub(crate) const PAGE_IMAGE: &str = "pdf-image:";

/// Decoded images by the name that their `IMAGE` entities carry.
pub(crate) type PageImages = HashMap<PathBuf, Arc<DecodedRasterImage>>;

/// Put the images of a page into `doc` in the paint order of the page without writing files.
/// `room` is what is left of the layout byte budget and `seen` tracks image keys already charged
/// on earlier pages so shared images are never double-deducted. Also returns whether every image
/// found its place.
pub(crate) fn attach_in_memory(
    doc: &mut CadDocument,
    images: Vec<RawRasterImage>,
    base_stream_order: &[(Handle, usize)],
    room: &mut usize,
    seen: &mut HashSet<PathBuf>,
) -> (PageImages, bool) {
    let mut decoded = PageImages::new();
    let mut complete = true;
    if images.is_empty() {
        return (decoded, complete);
    }
    let mut order = base_stream_order.to_vec();
    for mut ri in images {
        let name = format!("{PAGE_IMAGE}{}x{}:{}", ri.width, ri.height, ri.hash_hex);
        let key = PathBuf::from(&name);
        let charged = seen.contains(&key);
        let known = decoded.contains_key(&key);
        let frame = compute_wcs_image_frame(&ri, 1.0).filter(|_| charged || known || ri.rgba.len() <= *room);
        let placed = frame.and_then(|frame| {
            doc.add_entity(EntityType::RasterImage(Box::new(placed_image(&ri, &name, frame)))).ok()
        });
        let Some(handle) = placed else {
            complete = false;
            continue;
        };
        order.push((handle, ri.stream_seq));
        if !known {
            if !charged {
                *room = room.saturating_sub(ri.rgba.len());
                seen.insert(key.clone());
            }
            premultiply_rgba(&mut ri.rgba);
            let image = DecodedRasterImage {
                width: ri.width,
                height: ri.height,
                rgba_premul: ri.rgba,
                raw_jpeg: None,
                source_path: key.clone(),
            };
            decoded.insert(key, Arc::new(image));
        }
    }
    attach_sort_order_by_stream_seq(doc, order);
    (decoded, complete)
}

/// Write deduplicated sidecar PNGs into `<out_dir>/<out_stem>_images/` and attach linked
/// `IMAGE` + `IMAGEDEF` + `IMAGEDEF_REACTOR` records to `doc` in exact PDF stream painter's order.
pub(crate) fn write_sidecar_images_and_attach(
    doc: &mut CadDocument,
    images: &[RawRasterImage],
    base_stream_order: &[(Handle, usize)],
    out_path: &Path,
    coord_scale: f64,
) -> Result<PdfImageExportReport, CadError> {
    if images.is_empty() {
        return Ok(PdfImageExportReport::default());
    }
    let stem = out_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("pdf_export");
    let sidecar_dir_name = format!("{stem}_images");
    let parent = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let sidecar_abs_dir = parent.join(&sidecar_dir_name);
    let image_dict_handle = ensure_image_dict(doc)?;

    let mut defs: HashMap<String, (Handle, String)> = HashMap::new();
    let mut all_order: Vec<(Handle, usize)> = base_stream_order.to_vec();
    let mut report = PdfImageExportReport::default();

    for ri in images {
        if ri.layer != "0" && !doc.layers.contains(&ri.layer) {
            let _ = doc.layers.add(acadrust::tables::Layer::new(ri.layer.clone()));
        }
        let Some((origin, u_vec, v_vec)) = compute_wcs_image_frame(ri, coord_scale) else {
            report.skipped_images = report.skipped_images.saturating_add(1);
            continue;
        };
        let (def_handle, rel_path) = if let Some(existing) = defs.get(&ri.hash_hex) {
            existing.clone()
        } else {
            let short_hash = &ri.hash_hex[..ri.hash_hex.len().min(16)];
            let png_name = format!("img_{short_hash}.png");
            write_sidecar_png(&sidecar_abs_dir, &png_name, ri)?;
            let rel_path = format!("{sidecar_dir_name}/{png_name}");
            let mut def = ImageDefinition::with_dimensions(&rel_path, ri.width, ri.height);
            let def_handle = doc.allocate_handle();
            def.handle = def_handle;
            def.owner = image_dict_handle;
            def.is_loaded = true;
            def.pixel_size = (u_vec.x.hypot(u_vec.y), v_vec.x.hypot(v_vec.y));
            def.reactors.push(image_dict_handle);
            doc.objects
                .insert(def_handle, ObjectType::ImageDefinition(def));
            if let Some(ObjectType::Dictionary(dict)) = doc.objects.get_mut(&image_dict_handle) {
                dict.add_entry(format!("img_{short_hash}"), def_handle);
            }
            defs.insert(ri.hash_hex.clone(), (def_handle, rel_path.clone()));
            report.unique_files = report.unique_files.saturating_add(1);
            (def_handle, rel_path)
        };

        let mut img_ent = placed_image(ri, &rel_path, (origin, u_vec, v_vec));
        img_ent.definition_handle = Some(def_handle);
        if let Ok(img_handle) = doc.add_entity(EntityType::RasterImage(Box::new(img_ent))) {
            let reactor_handle = doc.allocate_handle();
            let mut reactor = ImageDefinitionReactor::new(img_handle);
            reactor.handle = reactor_handle;
            reactor.owner = img_handle;
            doc.objects
                .insert(reactor_handle, ObjectType::ImageDefinitionReactor(reactor));
            if let Some(EntityType::RasterImage(stored)) = doc.get_entity_mut(img_handle) {
                stored.definition_reactor_handle = Some(reactor_handle);
            }
            if let Some(ObjectType::ImageDefinition(def)) = doc.objects.get_mut(&def_handle) {
                def.reactors.push(reactor_handle);
            }
            all_order.push((img_handle, ri.stream_seq));
            report.exported_images = report.exported_images.saturating_add(1);
        } else {
            report.skipped_images = report.skipped_images.saturating_add(1);
        }
    }

    attach_sort_order_by_stream_seq(doc, all_order);
    if report.unique_files > 0 {
        report.sidecar_dir = Some(sidecar_abs_dir.to_string_lossy().into_owned());
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_boundary_eps_scales_with_image_span() {
        // Tiny micro-scale image (0.001 x 0.001 mm) inset by 5e-5 mm:
        // must produce a clip boundary (old absolute `eps = 1e-4` would miss it).
        let micro = RawRasterImage {
            hash_hex: "0".repeat(32),
            width: 10,
            height: 10,
            rgba: vec![255; 10 * 10 * 4],
            transform: Affine::scale(0.0001),
            clip_rect: Some(Rect::new(5e-5, 0.0, 0.001, 0.001)),
            layer: "0".to_string(),
            stream_seq: 0,
        };
        assert!(compute_optional_clip_boundary(&micro).is_some());

        // Large 100 x 100 mm image whose clip matches within `img_span * 1e-6` (~1.4e-4 mm):
        // treated as fully covering -> no spurious clip boundary.
        let full = RawRasterImage {
            hash_hex: "1".repeat(32),
            width: 100,
            height: 100,
            rgba: vec![255; 100 * 100 * 4],
            transform: Affine::IDENTITY,
            clip_rect: Some(Rect::new(5e-5, 0.0, 100.0, 100.0)),
            layer: "0".to_string(),
            stream_seq: 0,
        };
        assert!(compute_optional_clip_boundary(&full).is_none());
    }

    #[test]
    fn sort_order_drops_stale_handles_appends_new_and_uses_unique_live_keys() {
        use acadrust::entities::Line;

        let mut doc = CadDocument::new();
        let h_keep_late = doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0)))
            .unwrap();
        let h_deleted = doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 1.0, 0.0, 1.0, 1.0, 0.0)))
            .unwrap();
        let h_keep_early = doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 2.0, 0.0, 1.0, 2.0, 0.0)))
            .unwrap();
        let _ = doc.remove_entity(h_deleted);
        let h_recovered_new = doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 3.0, 0.0, 1.0, 3.0, 0.0)))
            .unwrap();

        attach_sort_order_by_stream_seq(
            &mut doc,
            vec![
                (h_keep_late, 3),
                (h_deleted, 2),
                (h_keep_early, 1),
                (h_keep_early, 4),
            ],
        );

        let st = doc
            .objects
            .values()
            .find_map(|obj| match obj {
                ObjectType::SortEntitiesTable(t) => Some(t),
                _ => None,
            })
            .expect("ACAD_SORTENTS table created");
        let pairs: Vec<(Handle, Handle)> = st
            .entries()
            .map(|e| (e.entity_handle, e.sort_handle))
            .collect();
        let mut expected_keys = vec![h_keep_early, h_keep_late, h_recovered_new];
        expected_keys.sort_unstable();
        assert_eq!(
            pairs.iter().map(|&(ent, _)| ent).collect::<Vec<_>>(),
            vec![h_keep_early, h_keep_late, h_recovered_new]
        );
        assert_eq!(
            pairs.iter().map(|&(_, key)| key).collect::<Vec<_>>(),
            expected_keys
        );
    }
}
