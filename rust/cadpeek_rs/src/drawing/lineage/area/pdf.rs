//! Opt-in, one-page net drawing. The page is independently decoded and
//! matched against the replay before exact model coordinates are restored.
use super::{archive, bad, build, verify_record, CadError, Drawing, Index, Record};
use crate::cache_version::{check_cancelled_typed, persist_noclobber_with_umask, FileVersion};
use crate::pdf_export::{export_pdf_to_vec, PdfExportMemOpts};
use crate::pdf_ingest::{
    load_single_pdf_page_for_export_with_mode, PdfExportOutcome, PdfMaterialization, PdfScaleMode,
    PT_TO_MM,
};
use crate::pdf_origin::{checksum, NET_AREAS};
use acadrust::EntityType;
use lopdf::{dictionary, Object};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Link {
    drawing_snapshot: String,
    model_offset_mm: [f64; 2],
    mm_per_pt: f64,
    pub(super) instances: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    record: Record,
    link: Link,
}

fn runtime(error: impl std::fmt::Display) -> CadError {
    CadError::runtime(format!("net drawing PDF: {error}"))
}

fn stale() -> CadError {
    CadError::stale_source("PDF geometry does not match net area evidence")
}

fn render(file: &str, record: Record, version: String) -> Result<lopdf::Document, CadError> {
    let (report, bytes) = export_pdf_to_vec(&PdfExportMemOpts {
        path: file,
        layout: "Model",
        auto_rotate: false,
        theme: "light",
        bbox_opt: None,
        font_path: None,
        ctb_path: None,
        coord_grid: false,
        layers: None,
        physical: false,
        stb_layers: None,
        shx_dir: None,
    })?;
    let [page] = report.pages.as_slice() else {
        return Err(stale());
    };
    if page.lossy_closed_shapes != 0 {
        return Err(CadError::stale_source("lossy net drawing PDF"));
    }
    let link = Link {
        drawing_snapshot: version,
        model_offset_mm: page.model_offset.ok_or_else(stale)?,
        mm_per_pt: page.model_mm_per_paper_mm.ok_or_else(stale)? * PT_TO_MM,
        instances: record
            .areas
            .iter()
            .flat_map(|a| a.outputs.iter().cloned())
            .collect(),
    };
    let data = serde_json::to_vec(&Envelope { record, link }).map_err(runtime)?;
    if data.len() > crate::pdf_guard::MAX_PDF_CONTENT_STREAM_BYTES
        || data.len() as u64 > crate::drawing::MAX_SPEC_JSON_BYTES
    {
        return Err(CadError::resource_limit(
            "net area evidence exceeds PDF stream budget",
        ));
    }
    let mut pdf = lopdf::Document::load_mem(&bytes).map_err(runtime)?;
    let id = pdf.get_pages().get(&1).copied().ok_or_else(stale)?;
    // lopdf's page concatenation adds a newline even to a single stream.
    // Bind the same decoded bytes that hayro exposes to the importer.
    let streams = pdf.get_page_contents(id);
    let [stream_id] = streams.as_slice() else {
        return Err(stale());
    };
    let page_stream = pdf
        .get_object(*stream_id)
        .and_then(Object::as_stream)
        .map_err(runtime)?;
    let content = page_stream
        .decompressed_content_with_limit(crate::pdf_guard::MAX_PDF_CONTENT_STREAM_BYTES)
        .map_err(runtime)?;
    let dict = dictionary! { "Content" => Object::Name(checksum(&content, &data).into_bytes()) };
    let mut stream = lopdf::Stream::new(dict, data);
    stream.compress().map_err(runtime)?;
    let reference = pdf.add_object(stream);
    pdf.get_dictionary_mut(id)
        .map_err(runtime)?
        .set(NET_AREAS, reference);
    Ok(pdf)
}

pub fn export_evidence_pdf(file: &str, out: &str) -> Result<Value, CadError> {
    let target = Path::new(out);
    if !target
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("pdf"))
    {
        return Err(CadError::invalid_args("--evidence-pdf requires a PDF path"));
    }
    let (source, _, version) =
        crate::doc_loader::load_versioned_doc_for_layout(file, "Model", None)?;
    let expected = verify_record(&source.doc, version.token(), false)?;
    let record = archive::read(&source.doc)?;
    let mut pdf = render(file, record, version.token())?;
    let mut tmp = tempfile::Builder::new()
        .suffix(".pdf")
        .tempfile_in(target.parent().unwrap_or(Path::new(".")))
        .map_err(runtime)?;
    pdf.save_to(tmp.as_file_mut()).map_err(runtime)?;
    let mut result = replay(tmp.path().to_str().ok_or_else(stale)?)?;
    if expected["components_verified"] != result["components_verified"]
        || !version.unchanged(Path::new(file))
    {
        return Err(stale());
    }
    check_cancelled_typed()?;
    persist_noclobber_with_umask(tmp.into_temp_path(), target).map_err(runtime)?;
    result["out_path"] = json!(out);
    Ok(result)
}

pub(super) fn replay(file: &str) -> Result<Value, CadError> {
    let path = Path::new(file);
    let version = FileVersion::read(path, None)?;
    let mut page = load_single_pdf_page_for_export_with_mode(
        path,
        1,
        PdfScaleMode::Auto,
        crate::pdf_curves::PdfCurveMode::Native,
        PdfMaterialization {
            use_source_identity: true,
            ..Default::default()
        },
    )?;
    crate::drawing::lineage::initialize(&mut page.doc)?;
    if restore(&mut page)? == 0 {
        return Err(CadError::invalid_args("no embedded net area evidence"));
    }
    if !version.unchanged(path) {
        return Err(stale());
    }
    verify_record(&page.doc, version.token(), true)
}

pub(crate) fn restore(page: &mut PdfExportOutcome) -> Result<usize, CadError> {
    let Some(data) = page.area_data.take() else {
        return Ok(0);
    };
    if data.len() as u64 > crate::drawing::MAX_SPEC_JSON_BYTES
        || page.page_count != 1
        || page.truncated_entities
        || page.approximate_clips != 0
        || page.raster_images != 0
        || page.unsupported_patterns != 0
        || page.unsupported_shadings != 0
        || page.doc.header.insertion_units != 4
    {
        return Err(stale());
    }
    let Envelope { mut record, link } = serde_json::from_slice(&data).map_err(|_| stale())?;
    if !link.mm_per_pt.is_finite()
        || link.mm_per_pt <= 0.
        || page.scale_source != "pdf_vp_measure"
        || (page.coord_scale * PT_TO_MM) as f32 != link.mm_per_pt as f32
        || link.model_offset_mm.iter().any(|v| !v.is_finite())
        || link
            .instances
            .iter()
            .ne(record.areas.iter().flat_map(|a| a.outputs.iter()))
    {
        return Err(stale());
    }
    let (spec, _) = record.reconstruct(None)?;
    let drawing = Drawing::deserialize(&spec).map_err(|e| bad(&e.to_string()))?;
    let (native, batch) = build(drawing).map_err(CadError::from)?;
    let ids = Index::persisted(&page.doc)?.ok_or_else(stale)?;
    let mut found = HashMap::new();
    for entity in page.doc.entities() {
        let origin = cad_kernel::origin::saved(entity.common()).ok_or_else(stale)?;
        if origin.kind != "HATCH"
            || origin.part != 0
            || found
                .insert(format!("{:032x}", origin.instance), entity.common().handle)
                .is_some()
        {
            return Err(stale());
        }
    }
    for area in &mut record.areas {
        for (index, id) in area.outputs.iter_mut().enumerate() {
            let h = found.remove(id).ok_or_else(stale)?;
            let want = batch
                .reference(&format!("room_{}_part_{index}", area.id))
                .map_err(CadError::from)?;
            let Some(EntityType::Hatch(source)) = native.get_entity(want) else {
                return Err(stale());
            };
            let Some(EntityType::Hatch(actual)) = page.doc.get_entity_mut(h) else {
                return Err(stale());
            };
            verify_hatch(source, actual, &link).map_err(|e| {
                CadError::stale_source(format!("area {} component {index}: {e}", area.id))
            })?;
            actual.paths.clone_from(&source.paths);
            *id = format!("{:032x}", ids.id(h));
        }
    }
    if !found.is_empty() {
        return Err(stale());
    }
    let count = link.instances.len();
    record.pdf_history.push(link);
    archive::write(&mut page.doc, &record)?;
    super::trace("measure.pdf_net_restore", &record);
    Ok(count)
}

fn verify_hatch(
    source: &acadrust::entities::Hatch,
    actual: &acadrust::entities::Hatch,
    link: &Link,
) -> Result<(), CadError> {
    use crate::pdf_export::page_points::{AREA_TOLERANCE, STEPS_PER_PT};
    use acadrust::entities::hatch::BoundaryEdge;
    use cad_kernel::geom2d::signed_walk_area;
    if source.paths.len() != actual.paths.len() {
        return Err(stale());
    }
    let [dx, dy] = link.model_offset_mm;
    let step = link.mm_per_pt / STEPS_PER_PT;
    for (a, b) in source.paths.iter().zip(&actual.paths) {
        let ([BoundaryEdge::Polyline(p)], [BoundaryEdge::Polyline(q)]) =
            (a.edges.as_slice(), b.edges.as_slice())
        else {
            return Err(stale());
        };
        let mut vertices = q.vertices.as_slice();
        if vertices.len() == p.vertices.len() + 1
            && vertices
                .last()
                .zip(vertices.first())
                .is_some_and(|(a, b)| (a.x - b.x).abs() <= step && (a.y - b.y).abs() <= step)
        {
            vertices = &vertices[..p.vertices.len()];
        }
        if !q.is_closed || p.vertices.len() != vertices.len() {
            return Err(CadError::stale_source(format!(
                "PDF ring vertices {} vs {}",
                p.vertices.len(),
                q.vertices.len()
            )));
        }
        if !p
            .vertices
            .iter()
            .zip(vertices)
            .all(|(v, w)| (v.x + dx - w.x).abs() <= step && (v.y + dy - w.y).abs() <= step)
        {
            return Err(CadError::stale_source("PDF ring vertices moved"));
        }
        let start = signed_walk_area(p.vertices.iter().map(|v| [v.x, v.y]));
        let end = signed_walk_area(q.vertices.iter().map(|v| [v.x, v.y]));
        if start == 0. || (start - end).abs() > AREA_TOLERANCE * start.abs() {
            return Err(CadError::stale_source("PDF ring area changed"));
        }
    }
    Ok(())
}
