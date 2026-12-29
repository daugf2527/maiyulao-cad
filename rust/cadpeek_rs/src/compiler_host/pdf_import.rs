//! Host bridge for explicit vector-PDF materialization (`cad.importPdf` & `doc.saveAs`).
//! Re-encodes use drawing validation. Immutable DWG copies use full content verification.

use std::path::Path;

use acadrust::{CadDocument, DxfVersion};
use serde_json::{json, Map, Value};

use crate::pdf_curves::PdfCurveMode;
use crate::pdf_images::PdfImageMode;
use crate::pdf_ingest::{
    load_single_pdf_page_for_export_with_mode, PdfMaterialization, PdfPageContent, PdfScaleMode,
};
use crate::writeback::{publish_document_checked, PublishMode};

/// Hybrid scanned-underlay heuristic: refuse silent DXF creation when more than half the sheet
/// is covered by raster imagery and fewer than this many vector entities sit on top (e.g. only
/// a border or e-stamp). Callers may opt in with `{ allowPartialHybrid: true }`.
pub(super) const HYBRID_STAMP_MAX_VECTORS: usize = 500;

fn parse_scale_mode(opts: Option<&Map<String, Value>>) -> Result<PdfScaleMode, String> {
    let Some(raw) = opts.and_then(|o| o.get("scale")) else {
        return Ok(PdfScaleMode::Auto);
    };
    if raw.is_null() {
        return Ok(PdfScaleMode::Auto);
    }
    if let Some(s) = raw.as_str() {
        return match s.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(PdfScaleMode::Auto),
            "paper" => Ok(PdfScaleMode::Paper),
            other => Err(format!(
                "InvalidArgs: importPdf scale must be 'auto', 'paper', or a positive number (got '{other}')"
            )),
        };
    }
    if let Some(n) = raw.as_f64() {
        if crate::pdf_ingest::valid_import_scale(n) {
            return Ok(PdfScaleMode::Fixed(n));
        }
    }
    Err("InvalidArgs: importPdf scale must be 'auto', 'paper', or a positive finite number".to_owned())
}

/// Resolves an option that takes a canonical camelCase key and a snake_case alias.
///
/// `parse` reads every spelling the caller supplies, so a value under a shadowed alias is still
/// refused instead of silently dropped (#994); it sees `None` for an absent key and returns the
/// option's default. When both spellings are present the canonical key decides, even as an
/// explicit `null`, and its error is reported before the alias's.
fn aliased_option<T, E>(
    opts: Option<&Map<String, Value>>,
    canonical: &str,
    alias: &str,
    parse: impl Fn(&str, Option<&Value>) -> Result<T, E>,
) -> Result<T, E> {
    let canonical_value = opts
        .and_then(|o| o.get(canonical))
        .map(|raw| parse(canonical, Some(raw)))
        .transpose()?;
    let alias_value = parse(alias, opts.and_then(|o| o.get(alias)))?;
    Ok(canonical_value.unwrap_or(alias_value))
}

fn parse_curve_mode(opts: Option<&Map<String, Value>>) -> Result<PdfCurveMode, crate::CadError> {
    aliased_option(opts, "curveMode", "curve_mode", curve_mode_value)
}

/// One spelling of `curveMode`: absent, `null` or blank is `native`; the error names `key`.
fn curve_mode_value(key: &str, raw: Option<&Value>) -> Result<PdfCurveMode, crate::CadError> {
    let Some(raw) = raw.filter(|v| !v.is_null()) else {
        return Ok(PdfCurveMode::Native);
    };
    match raw.as_str().map(|s| s.trim().to_ascii_lowercase()) {
        Some(ref s) if s.is_empty() || s == "native" => Ok(PdfCurveMode::Native),
        Some(ref s) if s == "biarc" => Ok(PdfCurveMode::Biarc),
        _ => Err(crate::CadError::invalid_args(format!("importPdf {key} must be 'native' or 'biarc'"))),
    }
}

fn parse_recover_mode(opts: Option<&Map<String, Value>>) -> Result<bool, String> {
    let Some(raw) = opts.and_then(|o| o.get("mode")) else {
        return Ok(false);
    };
    if raw.is_null() {
        return Ok(false);
    }
    match raw.as_str().map(|s| s.trim().to_ascii_lowercase()) {
        Some(ref s) if s.is_empty() || s == "visual" => Ok(false),
        Some(ref s) if s == "recover" => Ok(true),
        _ => Err("InvalidArgs: importPdf mode must be 'visual' or 'recover'".to_owned()),
    }
}

fn parse_image_mode(opts: Option<&Map<String, Value>>) -> Result<PdfImageMode, String> {
    let Some(raw) = opts.and_then(|o| o.get("images")) else {
        return Ok(PdfImageMode::Sidecar);
    };
    if raw.is_null() {
        return Ok(PdfImageMode::Sidecar);
    }
    match raw.as_str().map(|s| s.trim().to_ascii_lowercase()) {
        Some(ref s) if s.is_empty() || s == "sidecar" => Ok(PdfImageMode::Sidecar),
        Some(ref s) if s == "skip" => Ok(PdfImageMode::Skip),
        _ => Err("InvalidArgs: importPdf images must be 'sidecar' or 'skip'".to_owned()),
    }
}

/// Reads `allowPartialHybrid` and its snake_case alias `allow_partial_hybrid` (#994).
///
/// Every spelling the caller supplies must be a JSON boolean or `null`, like the sibling
/// switches read through [`import_flag`]: a shadowed alias is still type-checked, so a value
/// such as `"yes"` is never silently dropped. When both spellings are present the canonical
/// key decides, even when it is an explicit `null` (the same precedence as `curveMode`).
fn parse_allow_partial_hybrid(opts: Option<&Map<String, Value>>) -> Result<bool, crate::CadError> {
    aliased_option(opts, "allowPartialHybrid", "allow_partial_hybrid", flag_value)
}

/// `allowEmptyPage: true` keeps a blank source page as an explicitly reported empty drawing
/// (`page_content: "blank"`, `empty_output: true`) instead of refusing it (#919).
fn parse_allow_empty_page(opts: Option<&Map<String, Value>>) -> Result<bool, crate::CadError> {
    import_flag(opts, "allowEmptyPage")
}

fn parse_page_1based(opts: Option<&Map<String, Value>>) -> Result<usize, String> {
    let Some(raw) = opts.and_then(|o| o.get("page")) else {
        return Ok(1);
    };
    if raw.is_null() {
        return Ok(1);
    }
    let Some(n) = raw.as_u64() else {
        return Err("InvalidArgs: importPdf page must be a positive 1-based integer".to_owned());
    };
    let page = usize::try_from(n).unwrap_or(0);
    if page == 0 {
        return Err("InvalidArgs: importPdf page must be >= 1".to_owned());
    }
    Ok(page)
}

/// Structured `CoachError` payload carried verbatim as the error text: JS callers get `e.code`
/// and `e.detail`, and the CLI bridge [`cad_error_from_host`] keeps a canonical `code` typed.
fn coach_error(code: &str, message: &str, detail: Value) -> crate::CadError {
    crate::CadError::runtime(
        json!({
            "code": code,
            "name": "CoachError",
            "message": message,
            "detail": detail,
        })
        .to_string(),
    )
}

fn build_handoff_detail(
    outcome: &crate::pdf_ingest::PdfExportOutcome,
    handoff: bool,
    raster_ai_handoff: Option<Value>,
) -> Value {
    json!({
        "handoff_to_vlm": handoff,
        "page": outcome.page_1based,
        "page_count": outcome.page_count,
        "vector_entities": outcome.vector_entities,
        "text_entities": outcome.text_entities,
        "raster_images": outcome.raster_images,
        "raster_coverage_ratio": outcome.raster_coverage_ratio,
        "has_raster_underlay": outcome.has_raster_underlay,
        "page_content": outcome.page_content.as_str(),
        "is_raster_only": outcome.is_raster_only(),
        "stroked_text_suspected": outcome.stroked_text_suspected,
        "unsupported_shadings": outcome.unsupported_shadings,
        "unsupported_patterns": outcome.unsupported_patterns,
        "approximate_clips": outcome.approximate_clips,
        "scale_ratio": outcome.scale_ratio,
        "scale_source": outcome.scale_source,
        "is_nts": outcome.is_nts,
        "truncated_entities": outcome.truncated_entities,
        "ai_handoff": raster_ai_handoff,
    })
}

/// Typed CLI error for a host error string. A `CoachError` payload whose `code` is a canonical
/// wire code (for example `EMPTY_DRAWING`) keeps that code and exit status instead of
/// degrading to `RUNTIME_ERROR`; any other string is classified as before.
pub fn cad_error_from_host(err: &str) -> crate::CadError {
    let typed = serde_json::from_str::<Value>(err).ok().and_then(|v| {
        let code = crate::CadErrorCode::from_code_str(v.get("code")?.as_str()?)?;
        let typed = crate::CadError::from_message(v.get("message")?.as_str()?);
        (typed.code() == code).then_some(typed)
    });
    typed.unwrap_or_else(|| crate::CadError::from_message(err))
}

/// Refuses to materialize a page with nothing CAD can hold (#919).
///
/// A blank page reports the canonical `EMPTY_DRAWING` code, which is what any later
/// `render` of a zero-entity output would report, now raised before anything is written
/// and carrying the source page number so batch callers can list it without counting it as
/// converted. A page whose only paint is unsupported is not blank: it reports
/// `PDF_CONTENT_UNMATERIALIZED` and has no opt-in, because an empty file would silently drop
/// that paint. Drawing and raster pages pass through to their own checks.
fn refuse_contentless_page(
    outcome: &crate::pdf_ingest::PdfExportOutcome,
    allow_empty_page: bool,
    detail: &Value,
) -> Result<(), crate::CadError> {
    let (page, pages) = (outcome.page_1based, outcome.page_count);
    match outcome.page_content {
        PdfPageContent::Blank if !allow_empty_page => Err(coach_error(
            "EMPTY_DRAWING",
            &format!(
                "EmptyFile: PDF page {page} of {pages} is blank (no vector paths, text, raster images or unsupported paint); nothing was written. Skip the page, or pass {{ allowEmptyPage: true }} to write an explicitly empty drawing."
            ),
            detail.clone(),
        )),
        PdfPageContent::Unmaterialized => Err(coach_error(
            "PDF_CONTENT_UNMATERIALIZED",
            &format!(
                "PDF page {page} of {pages} paints content but none of it could be materialized (unsupported_shadings={}, unsupported_patterns={}, truncated_entities={}); nothing was written. Inspect the page with a multimodal VLM instead of converting it to CAD.",
                outcome.unsupported_shadings, outcome.unsupported_patterns, outcome.truncated_entities
            ),
            detail.clone(),
        )),
        _ => Ok(()),
    }
}

/// Refuses a decoded page that must not become a CAD file (blank, unmaterialized, scanned, or a
/// scan under a sparse vector stamp) and reports whether the page is handed to a VLM.
fn check_page_convertible(
    outcome: &crate::pdf_ingest::PdfExportOutcome,
    allow_partial: bool,
    allow_empty_page: bool,
) -> Result<bool, crate::CadError> {
    let is_hybrid_stamp_only =
        outcome.has_raster_underlay && outcome.vector_entities < HYBRID_STAMP_MAX_VECTORS;
    let handoff = outcome.is_raster_only() || is_hybrid_stamp_only;
    let raster_ai_handoff = handoff.then(|| {
        super::pdf_ai_handoff::build_raster_only_ai_handoff(
            outcome.is_raster_only(),
            outcome.raster_images,
            outcome.raster_coverage_ratio,
        )
    });
    let detail = build_handoff_detail(outcome, handoff, raster_ai_handoff);
    refuse_contentless_page(outcome, allow_empty_page, &detail)?;
    if outcome.is_raster_only() && !allow_partial {
        return Err(coach_error(
            "RASTER_ONLY_HANDOFF_TO_VLM",
            "PDF page contains only raster imagery with no vector paths or text; inspect it directly with a multimodal VLM instead of converting to CAD.",
            detail,
        ));
    }
    if is_hybrid_stamp_only && !allow_partial {
        return Err(coach_error(
            "HYBRID_RASTER_HANDOFF_TO_VLM",
            "PDF page has a high-coverage scanned raster underlay with sparse vector overlays (e.g. stamps/border); hand it to a VLM or pass { allowPartialHybrid: true } to export vectors only.",
            detail,
        ));
    }
    Ok(handoff)
}

fn import_flag(opts: Option<&Map<String, Value>>, key: &str) -> Result<bool, crate::error_classify::CadError> {
    flag_value(key, opts.and_then(|o| o.get(key)))
}

/// One spelling of a boolean switch: absent or `null` is off; any other non-boolean is refused.
fn flag_value(key: &str, raw: Option<&Value>) -> Result<bool, crate::error_classify::CadError> {
    match raw {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(enabled)) => Ok(*enabled),
        Some(_) => Err(crate::error_classify::CadError::invalid_args(format!("{key} must be a boolean"))),
    }
}

fn materialization_options(
    opts: Option<&Map<String, Value>>,
    image_mode: PdfImageMode,
    recover_placements: bool,
) -> Result<PdfMaterialization, crate::CadError> {
    let use_source_identity = import_flag(opts, "useSourceIdentity")?;
    Ok(PdfMaterialization {
        capture_images: image_mode == PdfImageMode::Sidecar,
        separate_dimensions: import_flag(opts, "separateDimensions")?,
        preserve_coincident_lines: import_flag(opts, "preserveCoincidentLines")?,
        use_source_identity,
        recover_placements,
    })
}

/// Prepares a freshly materialized PDF document for publishing: restores the default
/// SHX + BigFont on `Standard` (#850), then initializes lineage and persists recovery.
fn finalize_pdf_export_doc(
    doc: &mut CadDocument,
    recovery: crate::drawing::lineage::pdf::Recovery,
) -> Result<(), crate::CadError> {
    crate::pdf_ingest::restore_pdf_export_standard_fonts(doc);
    crate::drawing::lineage::initialize(doc)?;
    recovery.persist(doc)
}

pub fn import_pdf_in_process(
    pdf_path: &Path,
    out_path: &Path,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, String> {
    let out_str = out_path.to_string_lossy();
    let (target, format) = crate::drawing::new_target(&out_str)?;
    let page = parse_page_1based(opts)?;
    let scale_mode = parse_scale_mode(opts)?;
    let curve_mode = parse_curve_mode(opts)?;
    let recover = parse_recover_mode(opts)?;
    let image_mode = parse_image_mode(opts)?;
    let allow_partial = parse_allow_partial_hybrid(opts)?;
    let allow_empty_page = parse_allow_empty_page(opts)?;

    let materialization = materialization_options(opts, image_mode, recover)?;
    let use_source_identity = materialization.use_source_identity;
    let preserve_coincident_lines = materialization.preserve_coincident_lines;
    let mut outcome = load_single_pdf_page_for_export_with_mode(
        pdf_path, page, scale_mode, curve_mode, materialization,
    )
    .map_err(|e| e.to_string())?;
    let handoff = check_page_convertible(&outcome, allow_partial, allow_empty_page)?;

    let decoded_count = outcome.vector_entities + outcome.text_entities;
    let mut recovery = crate::drawing::lineage::pdf::Recovery::default();
    let mut recover_report = if recover {
        Some(crate::cad_recover::run_full_pdf_recovery_for_export(
            &mut outcome,
            &mut recovery,
        ))
    } else {
        None
    };
    let stroked_text_rois = match recover_report.as_mut() {
        // Recovery clustered the glyph strokes before its stages ran and shielded exactly those
        // clusters; clustering the recovered page again would measure a different stroke set.
        Some(report) => std::mem::take(&mut report.stroked_text_rois),
        None if outcome.stroked_text_suspected => crate::cad_recover::cluster_stroked_text_rois(
            &outcome.doc,
            outcome.scale_ratio.unwrap_or(1.0),
        ),
        None => Vec::new(),
    };

    let image_report = if image_mode == PdfImageMode::Sidecar && !outcome.images.is_empty() {
        crate::pdf_images::write_sidecar_images_and_attach(
            &mut outcome.doc,
            &outcome.images,
            &outcome.entity_stream_order,
            out_path,
            outcome.coord_scale,
        )
        .map_err(|e| e.to_string())?
    } else {
        crate::pdf_images::PdfImageExportReport {
            skipped_images: outcome.raster_images,
            ..Default::default()
        }
    };
    let skipped_raster_images = outcome
        .skipped_raster_images
        .saturating_add(image_report.skipped_images);

    finalize_pdf_export_doc(&mut outcome.doc, recovery)?;
    // `doc` is moved out of `outcome` below, after which `&outcome` methods no longer borrow-check
    // (E0382); every later page-class query reads this `Copy` of the class instead.
    let page_content = outcome.page_content;
    let doc = outcome.doc;
    publish_document_checked(
        target,
        format == "dwg",
        PublishMode::CreateNew,
        None,
        &doc,
        |read| crate::drawing::validation::verify(&doc, read),
    )?;

    let ai_handoff = super::pdf_ai_handoff::build_pdf_ai_handoff(
        &super::pdf_ai_handoff::PdfHandoffCtx {
            out_path: &out_str,
            scale_source: &outcome.scale_source,
            is_raster_only: page_content.is_raster_only(),
            has_raster_underlay: outcome.has_raster_underlay,
            raster_images: outcome.raster_images,
            raster_coverage_ratio: outcome.raster_coverage_ratio,
            image_sidecar_dir: image_report.sidecar_dir.as_deref(),
            recover_report: recover_report.as_ref(),
            stroked_text_rois: &stroked_text_rois,
        },
    );
    if use_source_identity && crate::cad_trace::is_enabled() {
        crate::drawing::lineage::trace_import(&doc, page);
    }
    let empty_output = doc.entities().next().is_none();
    Ok(json!({
        "ok": true,
        "out_path": out_str,
        "format": format,
        "version": "AC1027",
        "page": outcome.page_1based,
        "page_count": outcome.page_count,
        "insertion_units": doc.header.insertion_units,
        "scale_ratio": outcome.scale_ratio,
        "scale_source": outcome.scale_source,
        "is_nts": outcome.is_nts,
        "vector_entities": outcome.vector_entities,
        "text_entities": outcome.text_entities,
        "raster_images": outcome.raster_images,
        "exported_images": image_report.exported_images,
        "unique_image_files": image_report.unique_files,
        "skipped_raster_images": skipped_raster_images,
        "image_sidecar_dir": image_report.sidecar_dir,
        "raster_coverage_ratio": outcome.raster_coverage_ratio,
        "has_raster_underlay": outcome.has_raster_underlay,
        "stroked_text_suspected": outcome.stroked_text_suspected,
        "unsupported_shadings": outcome.unsupported_shadings,
        "unsupported_patterns": outcome.unsupported_patterns,
        "approximate_clips": outcome.approximate_clips,
        "stroked_text_rois": stroked_text_rois,
        "dimension_nonplot_layer": outcome.dimension_layer,
        "preserve_coincident_lines": preserve_coincident_lines,
        "use_source_identity": use_source_identity,
        "source_entities": outcome.source_entities,
        "unattributed_entities": decoded_count.saturating_sub(outcome.source_entities),
        "recover_report": recover_report,
        "ai_handoff": ai_handoff,
        "mode": if recover { "recover" } else { "visual" },
        "page_content": page_content.as_str(),
        "empty_output": empty_output,
        "handoff_to_vlm": handoff,
        "truncated_entities": outcome.truncated_entities,
    }))
}

pub(super) fn save_doc_as_in_process(
    opened: &super::doc_handle::OpenDocHandle,
    out_path: &Path,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, String> {
    let cached = &opened.cached;
    let src_path = &opened.path;
    let out_str = out_path.to_string_lossy();
    let (target, format) = crate::drawing::new_target(&out_str)?;
    let is_pdf = src_path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    let allow_partial = parse_allow_partial_hybrid(opts)?;
    let allow_empty_page = parse_allow_empty_page(opts)?;
    if is_pdf && cached.probe.pdf_is_raster_only && !allow_partial {
        return Err(coach_error(
            "RASTER_ONLY_HANDOFF_TO_VLM",
            "Opened PDF is raster-only with no vector paths or text; hand it to a multimodal VLM instead of exporting to CAD.",
            json!({
                "handoff_to_vlm": true,
                "is_raster_only": true,
                "raster_images": cached.probe.pdf_raster_images,
                "raster_coverage_ratio": cached.probe.pdf_raster_coverage_ratio,
            }),
        )
        .into());
    }

    // A PDF that decoded to nothing (blank, or only paint the importer cannot represent) must not
    // become a zero-entity DWG/DXF reported as saved (#919). Raster-only PDFs are handled above.
    let decoded_nothing = cached.doc.entities().next().is_none();
    if is_pdf && !cached.probe.pdf_is_raster_only && !allow_empty_page && decoded_nothing {
        return Err(coach_error(
            "EMPTY_DRAWING",
            &format!(
                "EmptyFile: opened PDF ({} page(s)) decoded no vector paths, text or raster images; nothing was written. Pass {{ allowEmptyPage: true }} to save an explicitly empty drawing.",
                cached.probe.pdf_page_count
            ),
            json!({
                "page_count": cached.probe.pdf_page_count,
                "page_content": "blank_or_unmaterialized",
                "raster_images": cached.probe.pdf_raster_images,
            }),
        )
        .into());
    }

    let doc = &cached.doc;
    let native_dwg = format == "dwg"
        && src_path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dwg"));
    let snapshot = opts.is_none_or(|options| {
        options.is_empty()
            || (options.len() == 1 && options.get("reencode") == Some(&Value::Bool(false)))
    });
    if native_dwg && doc.dwg_source_version == Some(doc.version) && snapshot {
        crate::writeback::publish_dwg_snapshot(
            src_path, target, opened.version, cached.probe.file_size_bytes,
        ).map_err(String::from)?;
        return Ok(json!({
            "ok": true, "out_path": out_str, "format": format,
            "version": format!("{:?}", doc.version),
            "insertion_units": doc.header.insertion_units,
            "entity_count": doc.entities().count(),
            "write_mode": "byte_copy",
        }));
    }
    if native_dwg && crate::writeback::incomplete_source(&cached.probe) {
        let probe = &cached.probe;
        return Err(crate::CadError::lossy_write_refused(format!(
            "Incomplete DWG source (skipped={}, recovered={}, invalid={}, unknown={})",
            probe.skipped_records, probe.recovered_errors, probe.invalid_entities, probe.unknown_entities
        )).into());
    }
    if native_dwg {
        crate::writeback::inventory::source(src_path, doc).map_err(String::from)?;
    }
    let mut doc: CadDocument = (*cached.doc).clone();
    crate::drawing::lineage::append(&mut doc, Some(opened.version), Vec::new())?;
    if is_pdf {
        doc.version = DxfVersion::AC1027;
        // The cached PDF doc keeps `Standard` fonts cleared for inspection; restore the
        // default SHX + BigFont on the materialized DWG/DXF copy only (#850).
        crate::pdf_ingest::restore_pdf_export_standard_fonts(&mut doc);
    }
    let is_dwg = format == "dwg";
    crate::writeback::publish_document_checked_typed(
        target,
        is_dwg,
        PublishMode::CreateNew,
        Some(crate::writeback::SourceGuard { path: src_path, version: Some(opened.version) }),
        &doc,
        |read| {
            crate::drawing::validation::verify(&doc, read).map_err(crate::CadError::from)?;
            if native_dwg {
                let issues = crate::writeback::writeback_differences(&doc, read);
                if !issues.is_empty() {
                    return Err(crate::CadError::lossy_write_refused(issues.join(", ")));
                }
            }
            Ok(())
        },
    ).map_err(String::from)?;
    Ok(json!({
        "ok": true,
        "out_path": out_str,
        "format": format,
        "write_mode": "reencode",
        "version": format!("{:?}", doc.version),
        "insertion_units": doc.header.insertion_units,
        "entity_count": doc.entities().count(),
    }))
}

#[cfg(test)]
mod tests {
    use crate::compiler_host::{eval_cad_script, CompilerEvalOpts};
    use crate::pdf_ingest::tests::build_book_pdf;
    use serde_json::{json, Value};
    use std::collections::BTreeSet;
    use std::path::Path;

    /// A full-page scan under one stroked rectangle (the hybrid stamp page) and the bare scan.
    const HYBRID_STREAM: &str = "q 300 0 0 200 0 0 cm /Im0 Do Q 1 w 10 10 20 10 re S";
    const RASTER_STREAM: &str = "q 300 0 0 200 0 0 cm /Im0 Do Q";

    fn workspace_with_fixtures() -> (tempfile::TempDir, CompilerEvalOpts) {
        let dir = tempfile::tempdir().unwrap();
        for (name, stream) in [("hybrid.pdf", HYBRID_STREAM), ("raster.pdf", RASTER_STREAM)] {
            std::fs::write(dir.path().join(name), build_book_pdf(&[(300.0, 200.0, stream)], true))
                .unwrap();
        }
        let opts = CompilerEvalOpts { workspace: Some(dir.path().to_path_buf()), ..Default::default() };
        (dir, opts)
    }

    fn dir_entries(dir: &Path) -> BTreeSet<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    fn reopened_entity_count(path: &Path) -> usize {
        let doc = acadrust::DxfReader::from_file(path).unwrap().read().unwrap();
        doc.entities().count()
    }

    /// Asserts each refused call named `key` in its `InvalidArgs` text (not a raster gate) and
    /// that the workspace holds no output for it: neither the drawing nor its image sidecar.
    fn assert_invalid_args_without_output(dir: &Path, errors: &[Value]) {
        let entries = dir_entries(dir);
        for (i, error) in errors.iter().enumerate() {
            let key = error["key"].as_str().unwrap();
            let message = error["message"].as_str().unwrap();
            assert!(message.contains(&format!("InvalidArgs: {key} must be a boolean")), "{i}: {error}");
            assert!(!message.contains("HANDOFF_TO_VLM"), "{i}: {error}");
            let (drawing, sidecar) = (format!("invalid-{i}.dxf"), format!("invalid-{i}_images"));
            assert!(!entries.contains(&drawing) && !entries.contains(&sidecar), "{i}: {error} left {entries:?}");
        }
    }

    #[test]
    fn allow_partial_hybrid_is_checked_before_import_and_save_as() {
        let (dir, opts) = workspace_with_fixtures();
        let script = r#"
const doc = cad.open("hybrid.pdf");
const cases = [
  [{ allowPartialHybrid: "true" }, "allowPartialHybrid"],
  [{ allowPartialHybrid: 1 }, "allowPartialHybrid"],
  [{ allow_partial_hybrid: "yes" }, "allow_partial_hybrid"],
  [{ allowPartialHybrid: [], allow_partial_hybrid: true }, "allowPartialHybrid"],
];
const errors = [];
for (const [opts, key] of cases) {
  for (const run of [path => cad.importPdf("hybrid.pdf", path, opts),
                     path => doc.saveAs(path, opts)]) {
    const path = "invalid-" + errors.length + ".dxf";
    try { run(path); errors.push({ key, message: "accepted" }); }
    catch (e) { errors.push({ key, message: (e.code || "") + "|" + e.message }); }
  }
}
const saved = doc.saveAs("valid.dxf", { allowPartialHybrid: true });
doc.close();
const imported = cad.importPdf("hybrid.pdf", "alias.dxf", { allow_partial_hybrid: true });
return { errors, saved, imported };
"#;
        let out = eval_cad_script(script, &opts).unwrap();
        let result = &out["result"];
        let errors = result["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 8, "{result}");
        assert_invalid_args_without_output(dir.path(), errors);

        assert_eq!(result["saved"]["ok"], true, "{result}");
        assert_eq!(result["imported"]["ok"], true, "{result}");
        assert_eq!(result["imported"]["page_content"], "drawing", "{result}");
        for name in ["valid.dxf", "alias.dxf"] {
            assert!(reopened_entity_count(&dir.path().join(name)) > 0, "{name}");
        }
        // Nothing but the fixtures, the two exports and the alias import's image sidecar.
        let mut expected: BTreeSet<String> =
            ["hybrid.pdf", "raster.pdf", "valid.dxf", "alias.dxf"].map(String::from).into();
        if let Some(sidecar) = result["imported"]["image_sidecar_dir"].as_str() {
            expected.insert(Path::new(sidecar).file_name().unwrap().to_string_lossy().into_owned());
        }
        assert_eq!(dir_entries(dir.path()), expected, "{result}");
    }

    /// Edge cases around the alias: a shadowed alias is still type-checked, the canonical key
    /// (even `null` or `false`) decides end to end, validation runs before both raster gates,
    /// and the gates themselves still refuse without the opt-in, so the positives above prove
    /// the flag was read rather than ignored. A shadowed `curve_mode` is refused the same way,
    /// and an `undefined` canonical key is absent at the host boundary, so the alias decides.
    #[test]
    fn allow_partial_hybrid_alias_edges_and_gates_end_to_end() {
        let (dir, opts) = workspace_with_fixtures();
        let script = r#"
const hybrid = cad.open("hybrid.pdf");
const raster = cad.open("raster.pdf");
const cases = [
  [{ allowPartialHybrid: true, allow_partial_hybrid: "yes" }, "allow_partial_hybrid"],
  [{ allowPartialHybrid: null, allow_partial_hybrid: 0 }, "allow_partial_hybrid"],
  [{ allowPartialHybrid: "false" }, "allowPartialHybrid"],
  [{ allowPartialHybrid: {} }, "allowPartialHybrid"],
];
const errors = [];
for (const [opts, key] of cases) {
  for (const run of [path => cad.importPdf("hybrid.pdf", path, opts),
                     path => hybrid.saveAs(path, opts),
                     path => raster.saveAs(path, opts)]) {
    const path = "invalid-" + errors.length + ".dxf";
    try { run(path); errors.push({ key, message: "accepted" }); }
    catch (e) { errors.push({ key, message: (e.code || "") + "|" + e.message }); }
  }
}
const gate = (path, f) => { try { f(path); return "accepted"; } catch (e) { return e.code || e.message; } };
const gates = {
  importDefault: gate("refused-0.dxf", p => cad.importPdf("hybrid.pdf", p)),
  importCanonicalFalse: gate("refused-1.dxf",
    p => cad.importPdf("hybrid.pdf", p, { allowPartialHybrid: false, allow_partial_hybrid: true })),
  importCanonicalNull: gate("refused-2.dxf",
    p => cad.importPdf("hybrid.pdf", p, { allowPartialHybrid: null, allow_partial_hybrid: true })),
  saveRasterDefault: gate("refused-3.dxf", p => raster.saveAs(p)),
  saveRasterCanonicalFalse: gate("refused-4.dxf",
    p => raster.saveAs(p, { allowPartialHybrid: false, allow_partial_hybrid: true })),
};
const message = (path, f) => { try { f(path); return "accepted"; } catch (e) { return e.message; } };
const curveShadowed = {
  canonicalNative: message("refused-5.dxf", p => cad.importPdf("hybrid.pdf", p,
    { allowPartialHybrid: true, curveMode: "native", curve_mode: 5 })),
  canonicalNull: message("refused-6.dxf", p => cad.importPdf("hybrid.pdf", p,
    { allowPartialHybrid: true, curveMode: null, curve_mode: "spline" })),
};
// `undefined` never crosses the host boundary (as in JSON.stringify), so the alias decides.
const undefinedCanonical = cad.importPdf("hybrid.pdf", "undefined-canonical.dxf",
  { allowPartialHybrid: undefined, allow_partial_hybrid: true });
const rasterAlias = raster.saveAs("raster-alias.dxf", { allow_partial_hybrid: true });
const importBoth = cad.importPdf("hybrid.pdf", "both.dxf", { allowPartialHybrid: true, allow_partial_hybrid: false });
hybrid.close();
raster.close();
return { errors, gates, curveShadowed, undefinedCanonical: undefinedCanonical.ok, rasterAlias: rasterAlias.ok, importBoth: importBoth.ok };
"#;
        let out = eval_cad_script(script, &opts).unwrap();
        let result = &out["result"];
        let errors = result["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 12, "{result}");
        assert_invalid_args_without_output(dir.path(), errors);

        let gates = &result["gates"];
        for name in ["importDefault", "importCanonicalFalse", "importCanonicalNull"] {
            assert_eq!(gates[name], "HYBRID_RASTER_HANDOFF_TO_VLM", "{name}: {result}");
        }
        for name in ["saveRasterDefault", "saveRasterCanonicalFalse"] {
            assert_eq!(gates[name], "RASTER_ONLY_HANDOFF_TO_VLM", "{name}: {result}");
        }
        let curve_refusal = "InvalidArgs: importPdf curve_mode must be 'native' or 'biarc'";
        for name in ["canonicalNative", "canonicalNull"] {
            let text = result["curveShadowed"][name].as_str().unwrap();
            assert!(text.contains(curve_refusal), "{name}: {result}");
        }
        let entries = dir_entries(dir.path());
        assert!(!entries.iter().any(|e| e.starts_with("refused-")), "{entries:?}");
        assert_eq!(result["undefinedCanonical"], true, "{result}");
        assert!(reopened_entity_count(&dir.path().join("undefined-canonical.dxf")) > 0);

        assert_eq!(result["rasterAlias"], true, "{result}");
        assert_eq!(result["importBoth"], true, "{result}");
        assert!(reopened_entity_count(&dir.path().join("both.dxf")) > 0);
    }

    /// Options holding each `(key, value)` pair whose value is `Some`; `None` leaves the key out.
    fn options(pairs: [(&str, Option<&Value>); 2]) -> Value {
        let map: serde_json::Map<String, Value> = pairs
            .into_iter()
            .filter_map(|(key, value)| value.map(|v| (key.to_owned(), v.clone())))
            .collect();
        Value::Object(map)
    }

    /// Each state a well-formed spelling can be in: absent, `null`, `false`, `true`.
    fn flag_states() -> [Option<Value>; 4] {
        [None, Some(Value::Null), Some(json!(false)), Some(json!(true))]
    }

    /// Every invalid shape a switch can arrive in: strings that read as booleans, each number
    /// representation serde_json keeps (u64, i64 and f64, with their extremes, signed zero, the
    /// smallest positive float and a float equal to 1) and containers, empty or holding a bool.
    fn invalid_flag_values() -> Vec<Value> {
        let values = vec![
            json!("true"), json!("false"), json!(""), json!("null"), json!("1"),
            json!(0), json!(1), json!(-1), json!(u64::MAX), json!(i64::MIN),
            json!(0.5), json!(1.0), json!(-0.0), json!(f64::MIN_POSITIVE), json!(f64::MAX), json!(f64::MIN),
            json!([]), json!([true]), json!([null]), json!({}), json!({ "value": true }),
        ];
        // A non-finite float would serialize to `null` (a valid state), so guard the fixture.
        assert!(values.iter().all(|v| !v.is_null() && !v.is_boolean()), "{values:?}");
        values
    }

    /// The full contract: all 16 combinations of well-formed states against a literal truth
    /// table, then every invalid value under either spelling against every state of the other
    /// spelling (and under both), each refused with the exact `InvalidArgs` for the right key.
    #[test]
    fn allow_partial_hybrid_parser_contract() {
        use crate::CadError;
        const CANONICAL: &str = "allowPartialHybrid";
        const ALIAS: &str = "allow_partial_hybrid";
        let parse = |c: Option<&Value>, a: Option<&Value>| {
            let opts = options([(CANONICAL, c), (ALIAS, a)]);
            (super::parse_allow_partial_hybrid(opts.as_object()), opts)
        };
        assert_eq!(super::parse_allow_partial_hybrid(None), Ok(false));

        // EXPECTED[canonical][alias] over [absent, null, false, true]: a present canonical key
        // decides (null counts as off); only an absent one defers to the alias.
        const EXPECTED: [[bool; 4]; 4] = [
            [false, false, false, true],
            [false, false, false, false],
            [false, false, false, false],
            [true, true, true, true],
        ];
        let states = flag_states();
        for (ci, c) in states.iter().enumerate() {
            for (ai, a) in states.iter().enumerate() {
                let (got, opts) = parse(c.as_ref(), a.as_ref());
                assert_eq!(got, Ok(EXPECTED[ci][ai]), "{opts}");
            }
        }

        let refused = |key: &str| -> Result<bool, CadError> {
            Err(CadError::invalid_args(format!("{key} must be a boolean")))
        };
        let mut checked = 0;
        for bad in invalid_flag_values() {
            for other in &states {
                let (got, opts) = parse(Some(&bad), other.as_ref());
                assert_eq!(got, refused(CANONICAL), "{opts}");
                let (got, opts) = parse(other.as_ref(), Some(&bad));
                assert_eq!(got, refused(ALIAS), "{opts}");
                checked += 2;
            }
            // Both spellings invalid: the canonical key is reported first.
            let (got, opts) = parse(Some(&bad), Some(&bad));
            assert_eq!(got, refused(CANONICAL), "{opts}");
            checked += 1;
        }
        assert_eq!(checked, invalid_flag_values().len() * 9);

        // Only the two exact spellings are read: near-miss keys are not aliases, so they are
        // neither validated nor honoured.
        let near_misses = ["AllowPartialHybrid", "allowpartialhybrid", "allow-partial-hybrid", "allowPartialHybrid "];
        for near_miss in near_misses {
            for value in [json!("yes"), json!(true)] {
                let opts = options([(near_miss, Some(&value)), (ALIAS, None)]);
                assert_eq!(super::parse_allow_partial_hybrid(opts.as_object()), Ok(false), "{opts}");
            }
        }
    }

    /// `curveMode` shares the alias resolution: a shadowed `curve_mode` is still validated,
    /// the canonical key decides when present (even as `null`), and errors name their key.
    #[test]
    fn curve_mode_alias_parser_contract() {
        use crate::pdf_curves::PdfCurveMode::{self, Biarc, Native};
        use crate::CadError;
        const CANONICAL: &str = "curveMode";
        const ALIAS: &str = "curve_mode";
        let parse = |c: Option<&Value>, a: Option<&Value>| {
            let opts = options([(CANONICAL, c), (ALIAS, a)]);
            (super::parse_curve_mode(opts.as_object()), opts)
        };
        assert_eq!(super::parse_curve_mode(None), Ok(Native));

        // EXPECTED[canonical][alias] over [absent, null, native, biarc] (written in mixed case
        // and padding, which the parser normalizes).
        let states = [None, Some(Value::Null), Some(json!(" Native ")), Some(json!("BIARC"))];
        const EXPECTED: [[PdfCurveMode; 4]; 4] = [
            [Native, Native, Native, Biarc],
            [Native, Native, Native, Native],
            [Native, Native, Native, Native],
            [Biarc, Biarc, Biarc, Biarc],
        ];
        for (ci, c) in states.iter().enumerate() {
            for (ai, a) in states.iter().enumerate() {
                let (got, opts) = parse(c.as_ref(), a.as_ref());
                assert_eq!(got, Ok(EXPECTED[ci][ai]), "{opts}");
            }
        }

        let refused = |key: &str| -> Result<PdfCurveMode, CadError> {
            Err(CadError::invalid_args(format!("importPdf {key} must be 'native' or 'biarc'")))
        };
        let bad_values = [
            json!("spline"), json!("biarcs"), json!("native biarc"), json!(true), json!(false),
            json!(0), json!(-1), json!(u64::MAX), json!(0.5), json!(f64::MAX),
            json!([]), json!(["biarc"]), json!({}), json!({ "mode": "biarc" }),
        ];
        for bad in &bad_values {
            for other in &states {
                let (got, opts) = parse(Some(bad), other.as_ref());
                assert_eq!(got, refused(CANONICAL), "{opts}");
                let (got, opts) = parse(other.as_ref(), Some(bad));
                assert_eq!(got, refused(ALIAS), "{opts}");
            }
            let (got, opts) = parse(Some(bad), Some(bad));
            assert_eq!(got, refused(CANONICAL), "{opts}");
        }
    }
}
