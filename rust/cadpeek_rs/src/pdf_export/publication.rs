//! The destination is only replaced after a complete, verified PDF is on disk.
use crate::cache_version::check_cancelled;
use std::{fs, io::Write, path::Path};

fn adapt_layered_pdf(
    parsed: lopdf::Document,
    page_count: usize,
    layers: &super::Layers,
    cad: &acadrust::CadDocument,
) -> Result<Vec<u8>, crate::CadError> {
    let adapted = layers
        .adapt(parsed, cad)
        .map_err(|e| crate::CadError::runtime(format!("PDF layers: {e}")))?;
    let _reverify_budget = crate::memory_budget::reserve_typed(
        "PDF layered verify",
        adapted.len().saturating_mul(4),
    )?;
    let checked = lopdf::Document::load_mem(&adapted)
        .map_err(|e| crate::CadError::runtime(format!("Invalid layered PDF: {e}")))?;
    if checked.get_pages().len() != page_count {
        return Err(crate::CadError::runtime("Layered PDF page count mismatch"));
    }
    drop(checked);
    Ok(adapted)
}

pub(super) fn finalize_bytes(
    doc: krilla::Document,
    pages: &[super::PdfPageInfo],
    layers: &super::Layers,
    cad: &acadrust::CadDocument,
    degraded_reasons: &mut Vec<String>,
) -> Result<Vec<u8>, crate::CadError> {
    let page_count = pages.len();
    crate::cache_version::check_cancelled_typed()?;
    let raw = doc
        .finish()
        .map_err(|e| crate::CadError::runtime(format!("krilla PDF finalize failed: {e:?}")))?;
    crate::cache_version::check_cancelled_typed()?;
    let _pdf_verify_budget = crate::memory_budget::reserve_typed(
        "PDF finalize & verify",
        raw.len().saturating_mul(6),
    )?;
    let mut parsed = lopdf::Document::load_mem(&raw)
        .map_err(|e| crate::CadError::runtime(format!("Invalid PDF: {e}")))?;
    if page_count == 0 || parsed.get_pages().len() != page_count {
        return Err(crate::CadError::runtime("PDF page count mismatch"));
    }
    let has_vp = inject_iso32000_page_viewports(&mut parsed, pages)?;
    let has_3tr = rewrite_zero_fill_alpha_text_to_3tr(&mut parsed)?;
    let has_postproc = has_vp || has_3tr;
    if layers.enabled() {
        match adapt_layered_pdf(parsed, page_count, layers, cad) {
            Ok(adapted) => Ok(adapted),
            Err(e) if layers.required() => Err(e),
            Err(_) => {
                crate::cache_version::check_cancelled_typed()?;
                degraded_reasons.push("pdf_layers_unavailable".to_owned());
                save_raw_with_optional_vp(&raw, pages, has_postproc)
            }
        }
    } else {
        degraded_reasons.push("pdf_layers_unavailable".to_owned());
        if has_postproc {
            let mut out = Vec::with_capacity(raw.len() + 512);
            parsed
                .save_to(&mut out)
                .map_err(|e| crate::CadError::runtime(format!("PDF viewport save: {e}")))?;
            Ok(out)
        } else {
            Ok(raw)
        }
    }
}

pub(super) fn finish(
    doc: krilla::Document,
    source: &Path,
    target: &Path,
    pages: &[super::PdfPageInfo],
    layers: &super::Layers,
    cad: &acadrust::CadDocument,
    degraded_reasons: &mut Vec<String>,
) -> Result<f64, String> {
    let bytes = finalize_bytes(doc, pages, layers, cad, degraded_reasons).map_err(String::from)?;
    publish(source, target, &bytes, check_cancelled)?;
    Ok((bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0)
}

fn save_raw_with_optional_vp(
    raw: &[u8],
    pages: &[super::PdfPageInfo],
    has_postproc: bool,
) -> Result<Vec<u8>, crate::CadError> {
    if !has_postproc {
        return Ok(raw.to_vec());
    }
    let mut doc = lopdf::Document::load_mem(raw)
        .map_err(|e| crate::CadError::runtime(format!("Invalid PDF: {e}")))?;
    inject_iso32000_page_viewports(&mut doc, pages)?;
    rewrite_zero_fill_alpha_text_to_3tr(&mut doc)?;
    let mut out = Vec::with_capacity(raw.len() + 512);
    doc.save_to(&mut out)
        .map_err(|e| crate::CadError::runtime(format!("PDF viewport save: {e}")))?;
    Ok(out)
}

fn is_zero_fill_alpha_only(dict: &lopdf::Dictionary) -> bool {
    if dict.has(b"CA") {
        return false;
    }
    dict.get(b"ca")
        .ok()
        .and_then(|v| v.as_float().ok().or_else(|| v.as_i64().ok().map(|n| n as f32)))
        .is_some_and(|a| a.is_finite() && a.abs() <= 1e-6)
}

fn collect_zero_ca_extgstates(
    pdf: &lopdf::Document,
    resources: &lopdf::Dictionary,
) -> (
    std::collections::HashMap<Vec<u8>, bool>,
    Vec<lopdf::ObjectId>,
) {
    let mut zero_gs = std::collections::HashMap::new();
    let mut ref_ids = Vec::new();
    let Ok(gs_dict) = resources.get_deref(b"ExtGState", pdf).and_then(|o| o.as_dict()) else {
        return (zero_gs, ref_ids);
    };
    for (name, val) in gs_dict.iter() {
        let (dict, oid) = match val {
            lopdf::Object::Reference(id) => match pdf.get_dictionary(*id) {
                Ok(d) => (d, Some(*id)),
                Err(_) => continue,
            },
            lopdf::Object::Dictionary(d) => (d, None),
            _ => continue,
        };
        if is_zero_fill_alpha_only(dict) {
            let ca_only = dict.iter().all(|(k, _)| k == b"Type" || k == b"ca");
            zero_gs.insert(name.clone(), ca_only);
            if let Some(id) = oid {
                ref_ids.push(id);
            }
        }
    }
    (zero_gs, ref_ids)
}

fn rewrite_content_stream_zero_ca_to_3tr(
    data: &[u8],
    zero_gs: &std::collections::HashMap<Vec<u8>, bool>,
) -> Result<Option<Vec<u8>>, crate::CadError> {
    use lopdf::{
        content::{Content, Operation},
        Object,
    };
    let content = Content::decode(data)
        .map_err(|e| crate::CadError::runtime(format!("PDF content decode: {e}")))?;
    let mut out_ops = Vec::with_capacity(content.operations.len() + 8);
    let mut zero_stack: Vec<bool> = vec![false];
    let mut in_bt = false;
    let mut in_zero_bt = false;
    let mut changed = false;

    for op in content.operations {
        match op.operator.as_str() {
            "q" => {
                zero_stack.push(*zero_stack.last().unwrap_or(&false));
                out_ops.push(op);
            }
            "Q" => {
                if zero_stack.len() > 1 {
                    zero_stack.pop();
                }
                let active_zero = *zero_stack.last().unwrap_or(&false);
                if in_bt && active_zero != in_zero_bt {
                    out_ops.push(Operation::new(
                        "Tr",
                        vec![Object::Integer(if active_zero { 3 } else { 0 })],
                    ));
                    in_zero_bt = active_zero;
                    changed = true;
                }
                out_ops.push(op);
            }
            "gs" => {
                if let [Object::Name(name)] = op.operands.as_slice() {
                    if let Some(&ca_only) = zero_gs.get(name) {
                        if let Some(top) = zero_stack.last_mut() {
                            *top = true;
                        }
                        if in_bt && !in_zero_bt {
                            out_ops.push(Operation::new("Tr", vec![Object::Integer(3)]));
                            in_zero_bt = true;
                        }
                        changed = true;
                        if !ca_only {
                            out_ops.push(op);
                        }
                        continue;
                    }
                }
                if let Some(top) = zero_stack.last_mut() {
                    *top = false;
                }
                if in_bt && in_zero_bt {
                    out_ops.push(Operation::new("Tr", vec![Object::Integer(0)]));
                    in_zero_bt = false;
                    changed = true;
                }
                out_ops.push(op);
            }
            "BT" => {
                in_bt = true;
                out_ops.push(op);
                if *zero_stack.last().unwrap_or(&false) {
                    out_ops.push(Operation::new("Tr", vec![Object::Integer(3)]));
                    in_zero_bt = true;
                    changed = true;
                }
            }
            "ET" => {
                if in_zero_bt {
                    out_ops.push(Operation::new("Tr", vec![Object::Integer(0)]));
                    in_zero_bt = false;
                }
                in_bt = false;
                out_ops.push(op);
            }
            "Tr" if in_zero_bt => {
                // `krilla` emits an explicit `0 Tr` inside `BT..ET` before `TJ`; keep `3 Tr` active
                // (drop redundant `0 Tr` since `BT` already emitted `3 Tr`).
                changed = true;
            }
            _ => out_ops.push(op),
        }
    }
    if !changed {
        return Ok(None);
    }
    Content { operations: out_ops }
        .encode()
        .map(Some)
        .map_err(|e| crate::CadError::runtime(format!("PDF content encode: {e}")))
}

fn strip_inline_zero_ca(resources: &mut lopdf::Dictionary, zero_gs: &std::collections::HashMap<Vec<u8>, bool>) {
    let Ok(gs_obj) = resources.get_mut(b"ExtGState") else {
        return;
    };
    let Ok(gs_dict) = gs_obj.as_dict_mut() else {
        return;
    };
    for name in zero_gs.keys() {
        if let Ok(lopdf::Object::Dictionary(d)) = gs_dict.get_mut(name) {
            d.remove(b"ca");
        }
    }
}

/// Convert `krilla`'s zero-fill-alpha (`/ca 0`, `/CA` absent) `PDFSHX = 2` overlay text blocks
/// into standard ISO 32000-2 `3 Tr` (`DrawMode::Invisible`) text operators and strip `/ca 0`.
fn rewrite_zero_fill_alpha_text_to_3tr(pdf: &mut lopdf::Document) -> Result<bool, crate::CadError> {
    use std::collections::HashSet;
    let mut gs_ids_to_strip: HashSet<lopdf::ObjectId> = HashSet::new();
    let mut inline_res_ids: Vec<(lopdf::ObjectId, std::collections::HashMap<Vec<u8>, bool>)> = Vec::new();
    let mut changed = false;

    let page_ids: Vec<lopdf::ObjectId> = pdf.get_pages().into_values().collect();
    for page_id in page_ids {
        let Ok((direct, inherited)) = pdf.get_page_resources(page_id) else {
            continue;
        };
        let Some(resources) = direct
            .or_else(|| inherited.first().and_then(|id| pdf.get_dictionary(*id).ok()))
        else {
            continue;
        };
        let (zero_gs, ref_ids) = collect_zero_ca_extgstates(pdf, resources);
        if zero_gs.is_empty() {
            continue;
        }
        gs_ids_to_strip.extend(ref_ids);
        let mut data = Vec::new();
        for cid in pdf.get_page_contents(page_id) {
            if let Ok(stream) = pdf.get_object(cid).and_then(|o| o.as_stream()) {
                if let Ok(plain) = stream.get_plain_content() {
                    data.extend_from_slice(&plain);
                }
            }
        }
        if let Some(encoded) = rewrite_content_stream_zero_ca_to_3tr(&data, &zero_gs)? {
            let mut stream = lopdf::Stream::new(lopdf::Dictionary::new(), encoded);
            stream
                .compress()
                .map_err(|e| crate::CadError::runtime(format!("PDF stream compress: {e}")))?;
            let new_cid = pdf.add_object(stream);
            let page_dict = pdf
                .get_dictionary_mut(page_id)
                .map_err(|e| crate::CadError::runtime(format!("PDF page dictionary: {e}")))?;
            page_dict.set("Contents", new_cid);
            if let Ok(res_mut) = page_dict.get_mut(b"Resources").and_then(|o| o.as_dict_mut()) {
                strip_inline_zero_ca(res_mut, &zero_gs);
            }
            changed = true;
        }
    }

    let form_ids: Vec<lopdf::ObjectId> = pdf
        .objects
        .iter()
        .filter_map(|(&id, obj)| {
            let st = obj.as_stream().ok()?;
            let is_form = st
                .dict
                .get(b"Subtype")
                .ok()
                .and_then(|v| v.as_name().ok())
                == Some(b"Form");
            is_form.then_some(id)
        })
        .collect();
    for fid in form_ids {
        let Ok(st) = pdf.get_object(fid).and_then(|o| o.as_stream()) else {
            continue;
        };
        let Ok(res) = st.dict.get_deref(b"Resources", pdf).and_then(|o| o.as_dict()) else {
            continue;
        };
        let (zero_gs, ref_ids) = collect_zero_ca_extgstates(pdf, res);
        if zero_gs.is_empty() {
            continue;
        }
        gs_ids_to_strip.extend(ref_ids);
        let Ok(plain) = st.get_plain_content() else {
            continue;
        };
        if let Some(encoded) = rewrite_content_stream_zero_ca_to_3tr(&plain, &zero_gs)? {
            let st_mut = pdf
                .get_object_mut(fid)
                .and_then(|o| o.as_stream_mut())
                .map_err(|e| crate::CadError::runtime(format!("PDF form stream: {e}")))?;
            st_mut.set_plain_content(encoded);
            st_mut
                .compress()
                .map_err(|e| crate::CadError::runtime(format!("PDF form compress: {e}")))?;
            if let Ok(lopdf::Object::Reference(rid)) = st_mut.dict.get(b"Resources") {
                inline_res_ids.push((*rid, zero_gs));
            } else if let Ok(lopdf::Object::Dictionary(rd)) = st_mut.dict.get_mut(b"Resources") {
                strip_inline_zero_ca(rd, &zero_gs);
            }
            changed = true;
        }
    }

    for gs_id in gs_ids_to_strip {
        if let Ok(dict) = pdf.get_dictionary_mut(gs_id) {
            dict.remove(b"ca");
        }
    }
    for (rid, zero_gs) in inline_res_ids {
        if let Ok(rd) = pdf.get_dictionary_mut(rid) {
            strip_inline_zero_ca(rd, &zero_gs);
        }
    }
    Ok(changed)
}

/// Attach ISO 32000-1/2 §12.9 `/VP` dictionaries on calibrated PDF pages:
/// rectilinear scale (`/Subtype /RL`) plus optional geospatial (`/Subtype /GEO`) metadata.
fn inject_iso32000_page_viewports(
    pdf: &mut lopdf::Document,
    pages: &[super::PdfPageInfo],
) -> Result<bool, crate::CadError> {
    use lopdf::{dictionary, text_string, Object};
    let page_ids: Vec<lopdf::ObjectId> = pdf.get_pages().into_values().collect();
    let mut any_injected = false;
    for (page_id, info) in page_ids.into_iter().zip(pages) {
        // No single /Measure can describe this crop. Do not let round-trip
        // ingestion substitute the pre-fit title scale or one detail's dimensions.
        if info.ambiguous_frame_scale {
            pdf.get_dictionary_mut(page_id)
                .map_err(|e| crate::CadError::runtime(format!("PDF page dictionary: {e}")))?
                .set("MaiyulaoUncalibratedFrame", true);
            any_injected = true;
        }
        let mut vp_entries: Vec<Object> = Vec::new();
        let whole = info.vp_mm_per_pt.filter(|v| v.is_finite() && *v > 0.0).map(|mm_per_pt| {
            super::frame_scale::ViewMeasure {
                bounds: [0., 0., f64::from(info.width_pt), f64::from(info.height_pt)],
                mm_per_pt,
            }
        });
        for view in whole.iter().chain(&info.detail_measures) {
            let mm_per_pt = view.mm_per_pt;
            let paper_ratio = mm_per_pt / crate::pdf_ingest::PT_TO_MM;
            // ISO 32000-1/2 §12.9 Table 262: /X converts default user space (pt) -> mm;
            // /D converts from /X[0]'s unit (already mm) and /A from /X[0]'s unit squared
            // (already sq mm), so both carry identity factor C = 1.
            let nf_x = dictionary! {
                "Type" => "NumberFormat",
                "U" => text_string("mm"),
                "C" => Object::from(mm_per_pt),
                "D" => 100_000_i64,
            };
            let nf_dist = dictionary! {
                "Type" => "NumberFormat",
                "U" => text_string("mm"),
                "C" => Object::from(1.0_f64),
                "D" => 100_000_i64,
            };
            let nf_area = dictionary! {
                "Type" => "NumberFormat",
                "U" => text_string("sq mm"),
                "C" => Object::from(1.0_f64),
                "D" => 100_000_i64,
            };
            let measure_id = pdf.add_object(dictionary! {
                "Type" => "Measure",
                "Subtype" => "RL",
                "R" => text_string(&format!("1 mm = {paper_ratio:.6} mm")),
                "X" => vec![Object::Dictionary(nf_x)],
                "D" => vec![Object::Dictionary(nf_dist)],
                "A" => vec![Object::Dictionary(nf_area)],
            });
            vp_entries.push(Object::Dictionary(dictionary! {
                "Type" => "Viewport",
                "BBox" => Object::Array(view.bounds.into_iter().map(Object::from).collect()),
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
