//! The destination is only replaced after a complete, verified PDF is on disk.
use crate::cache_version::check_cancelled;
use std::{fs, io::Write, path::Path};

pub(super) fn finish(
    doc: krilla::Document,
    source: &Path,
    target: &Path,
    pages: &[super::PdfPageInfo],
    layers: &super::Layers,
    cad: &acadrust::CadDocument,
    degraded_reasons: &mut Vec<String>,
) -> Result<f64, String> {
    let page_count = pages.len();
    check_cancelled()?;
    let raw = doc
        .finish()
        .map_err(|e| format!("krilla PDF finalize failed: {e:?}"))?;
    check_cancelled()?;
    let _pdf_verify_budget = crate::memory_budget::reserve(
        "PDF finalize & verify",
        raw.len().saturating_mul(6),
    )?;
    let mut parsed = lopdf::Document::load_mem(&raw).map_err(|e| format!("Invalid PDF: {e}"))?;
    if page_count == 0 || parsed.get_pages().len() != page_count {
        return Err("PDF page count mismatch".to_owned());
    }
    let has_vp = inject_iso32000_page_viewports(&mut parsed, pages).map_err(String::from)?;
    let adapt = |doc_with_vp: lopdf::Document| -> Result<Vec<u8>, String> {
        let adapted = layers
            .adapt(doc_with_vp, cad)
            .map_err(|e| format!("PDF layers: {e}"))?;
        let _reverify_budget = crate::memory_budget::reserve(
            "PDF layered verify",
            adapted.len().saturating_mul(4),
        )?;
        let checked =
            lopdf::Document::load_mem(&adapted).map_err(|e| format!("Invalid layered PDF: {e}"))?;
        if checked.get_pages().len() != page_count {
            return Err("Layered PDF page count mismatch".to_owned());
        }
        drop(checked);
        Ok(adapted)
    };
    let bytes = if layers.enabled() {
        match adapt(parsed) {
            Ok(adapted) => adapted,
            Err(e) if layers.required() => return Err(e),
            Err(_) => {
                check_cancelled()?;
                degraded_reasons.push("pdf_layers_unavailable".to_owned());
                save_raw_with_optional_vp(&raw, pages, has_vp).map_err(String::from)?
            }
        }
    } else {
        degraded_reasons.push("pdf_layers_unavailable".to_owned());
        if has_vp {
            let mut out = Vec::with_capacity(raw.len() + 512);
            parsed
                .save_to(&mut out)
                .map_err(|e| format!("PDF viewport save: {e}"))?;
            out
        } else {
            raw
        }
    };
    publish(source, target, &bytes, check_cancelled)?;
    Ok((bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0)
}

fn save_raw_with_optional_vp(
    raw: &[u8],
    pages: &[super::PdfPageInfo],
    has_vp: bool,
) -> Result<Vec<u8>, crate::CadError> {
    if !has_vp {
        return Ok(raw.to_vec());
    }
    let mut doc = lopdf::Document::load_mem(raw)
        .map_err(|e| crate::CadError::runtime(format!("Invalid PDF: {e}")))?;
    inject_iso32000_page_viewports(&mut doc, pages)?;
    let mut out = Vec::with_capacity(raw.len() + 512);
    doc.save_to(&mut out)
        .map_err(|e| crate::CadError::runtime(format!("PDF viewport save: {e}")))?;
    Ok(out)
}

/// Attach ISO 32000-1/2 §12.9 `/VP` dictionaries on calibrated Model-Space PDF pages:
/// rectilinear scale (`/Subtype /RL`) plus optional geospatial (`/Subtype /GEO`) metadata.
fn inject_iso32000_page_viewports(
    pdf: &mut lopdf::Document,
    pages: &[super::PdfPageInfo],
) -> Result<bool, crate::CadError> {
    use lopdf::{dictionary, text_string, Object};
    let page_ids: Vec<lopdf::ObjectId> = pdf.get_pages().into_values().collect();
    let mut any_injected = false;
    for (page_id, info) in page_ids.into_iter().zip(pages) {
        let mut vp_entries: Vec<Object> = Vec::new();
        if let Some(mm_per_pt) = info.vp_mm_per_pt.filter(|v| v.is_finite() && *v > 0.0) {
            let paper_ratio = mm_per_pt / (25.4 / 72.0);
            let nf_linear = dictionary! {
                "Type" => "NumberFormat",
                "U" => text_string("mm"),
                "C" => Object::from(mm_per_pt),
                "D" => 100_000_i64,
            };
            let nf_area = dictionary! {
                "Type" => "NumberFormat",
                "U" => text_string("sq mm"),
                "C" => Object::from(mm_per_pt * mm_per_pt),
                "D" => 100_000_i64,
            };
            let measure_id = pdf.add_object(dictionary! {
                "Type" => "Measure",
                "Subtype" => "RL",
                "R" => text_string(&format!("1 mm = {paper_ratio:.6} mm")),
                "X" => vec![Object::Dictionary(nf_linear.clone())],
                "D" => vec![Object::Dictionary(nf_linear)],
                "A" => vec![Object::Dictionary(nf_area)],
            });
            vp_entries.push(Object::Dictionary(dictionary! {
                "Type" => "Viewport",
                "BBox" => vec![
                    Object::from(0.0_f32),
                    Object::from(0.0_f32),
                    Object::from(info.width_pt),
                    Object::from(info.height_pt),
                ],
                "Name" => text_string(&info.layout),
                "Measure" => Object::Reference(measure_id),
            }));
        }
        if let Some(geo) = &info.geo_measure {
            let mut gcs_dict = dictionary! {
                "Type" => "GEOGCS",
                "WKT" => text_string(&geo.wkt),
            };
            if let Some(epsg) = geo.epsg {
                gcs_dict.set("EPSG", Object::from(i64::from(epsg)));
            }
            let gcs_id = pdf.add_object(gcs_dict);
            let gpts: Vec<Object> = geo
                .gpts_lat_lon
                .iter()
                .flat_map(|&[lat, lon]| [Object::from(lat), Object::from(lon)])
                .collect();
            let norm_quad = || {
                vec![
                    Object::from(0.0_f64),
                    Object::from(0.0_f64),
                    Object::from(0.0_f64),
                    Object::from(1.0_f64),
                    Object::from(1.0_f64),
                    Object::from(1.0_f64),
                    Object::from(1.0_f64),
                    Object::from(0.0_f64),
                ]
            };
            let geo_measure_id = pdf.add_object(dictionary! {
                "Type" => "Measure",
                "Subtype" => "GEO",
                "Bounds" => norm_quad(),
                "GCS" => Object::Reference(gcs_id),
                "LPTS" => norm_quad(),
                "GPTS" => gpts,
            });
            vp_entries.push(Object::Dictionary(dictionary! {
                "Type" => "Viewport",
                "BBox" => vec![
                    Object::from(0.0_f32),
                    Object::from(0.0_f32),
                    Object::from(info.width_pt),
                    Object::from(info.height_pt),
                ],
                "Name" => text_string(&format!("{} GEO", info.layout)),
                "Measure" => Object::Reference(geo_measure_id),
            }));
        }
        if vp_entries.is_empty() {
            continue;
        }
        let page_dict = pdf
            .get_dictionary_mut(page_id)
            .map_err(|e| crate::CadError::runtime(format!("PDF page dictionary: {e}")))?;
        page_dict.set("VP", vp_entries);
        any_injected = true;
    }
    Ok(any_injected)
}

fn publish(
    source: &Path,
    target: &Path,
    bytes: &[u8],
    before_replace: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("PDF directory: {e}"))?;
    if target.try_exists().map_err(|e| e.to_string())?
        && source.canonicalize().map_err(|e| e.to_string())?
            == target.canonicalize().map_err(|e| e.to_string())?
    {
        return Err("PDF output would overwrite the source drawing".to_owned());
    }
    let mut file = tempfile::Builder::new()
        .prefix(".cad-pdf-")
        .tempfile_in(parent)
        .map_err(|e| format!("PDF temporary file: {e}"))?;
    file.write_all(bytes)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|e| format!("PDF write: {e}"))?;
    let path = file.into_temp_path();
    before_replace()?;
    crate::cache_version::persist_temp_path_with_umask(path, target)
        .map_err(|e| format!("PDF replace: {}", e.error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_and_failed_replace_preserve_target_and_clean_temp() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("drawing.dxf");
        let target = dir.path().join("drawing.pdf");
        fs::write(&source, b"source").unwrap();
        fs::write(&target, b"existing").unwrap();
        let result = publish(&source, &target, b"new", || Err("cancelled".into()));
        assert_eq!(result.unwrap_err(), "cancelled");
        assert_eq!(fs::read(&target).unwrap(), b"existing");
        assert!(publish(&source, &source, b"new", check_cancelled).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"source");
        let blocked = dir.path().join("blocked");
        fs::create_dir(&blocked).unwrap();
        assert!(publish(&source, &blocked, b"new", check_cancelled).is_err());
        assert!(blocked.is_dir());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn concurrent_publication_keeps_one_complete_version() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("drawing.dxf");
        let target = dir.path().join("drawing.pdf");
        fs::write(&source, b"source").unwrap();
        fs::write(&target, b"old").unwrap();
        let gate = std::sync::Barrier::new(2);
        let write = |byte| {
            publish(&source, &target, &vec![byte; 65536], || {
                gate.wait();
                Ok(())
            })
        };
        std::thread::scope(|s| {
            let a = s.spawn(|| write(1));
            let b = s.spawn(|| write(2));
            a.join().unwrap().unwrap();
            b.join().unwrap().unwrap();
        });
        let result = fs::read(&target).unwrap();
        assert!(result == vec![1; 65536] || result == vec![2; 65536]);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn windows_open_handle_denies_replace() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("drawing.dxf");
        let target = dir.path().join("drawing.pdf");
        fs::write(&source, b"source").unwrap();
        fs::write(&target, b"old").unwrap();
        let handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&target)
            .unwrap();
        assert!(publish(&source, &target, b"new", check_cancelled).is_err());
        drop(handle);
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
