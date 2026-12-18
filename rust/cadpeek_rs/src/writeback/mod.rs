//! Staging, validation and publication for native drawing writers.
mod conservation;
mod fidelity;
mod preflight;
pub(crate) mod references;
pub(crate) use references::check_references;
pub(crate) use preflight::{inspect_dwg_write_losses, check_encoding};
use acadrust::{CadDocument, DwgWriter, DxfWriter};
pub(crate) use conservation::{same_attributes, same_common, same_review, same_spline_shape};
pub(crate) fn same_geometry_payload(a:&acadrust::EntityType,b:&acadrust::EntityType)->bool{conservation::same_payload(a,b)}
pub(crate) use fidelity::writeback_differences;
use std::{fs, path::Path};

pub(crate) fn same_target_path(input: &Path, output: &Path) -> bool {
    if input == output {
        return true;
    }
    #[cfg(unix)]
    if let (Ok(a), Ok(b)) = (input.metadata(), output.metadata()) {
        use std::os::unix::fs::MetadataExt;
        if a.dev() == b.dev() && a.ino() == b.ino() {
            return true;
        }
    }
    let Ok(in_canon) = input.canonicalize() else {
        return false;
    };
    if let Ok(out_canon) = output.canonicalize() {
        return in_canon == out_canon;
    }
    if let (Some(parent), Some(name)) = (output.parent(), output.file_name()) {
        let parent_dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(parent_canon) = parent_dir.canonicalize() {
            return parent_canon.join(name) == in_canon;
        }
    }
    false
}

/// Centralized publication gate executed BEFORE atomic target replacement (`persist`).
/// Any fidelity degradation (XREF resolution change, metadata loss, omitted records, proxy
/// format substitutions, version upgrade, or DWG diagnostics) uniformly refuses publication
/// when `strict_lossless` is enabled, keeping any pre-existing target untouched.
pub(crate) fn enforce_writeback_publication_gate(
    out_p: &Path,
    strict_lossless: bool,
    is_dwg_out: bool,
    allow_lossy_dwg: bool,
    degraded_reasons: &[String],
    readback_issues: &[String],
) -> Result<(), String> {
    if strict_lossless && (!degraded_reasons.is_empty() || !readback_issues.is_empty()) {
        let mut all_reasons: Vec<String> = degraded_reasons.to_vec();
        if !readback_issues.is_empty() {
            all_reasons.push(format!("readback_diff({})", readback_issues.join(", ")));
        }
        return Err(format!(
            "LOSSY_WRITE_REFUSED: refusing to publish '{}' under --strict-lossless ({}).",
            out_p.display(),
            all_reasons.join("; ")
        ));
    }
    if is_dwg_out && !allow_lossy_dwg && !readback_issues.is_empty() {
        return Err(format!(
            "Readback would lose {}",
            readback_issues.join(", ")
        ));
    }
    Ok(())
}

pub(crate) fn publish_annotation(
    source: &Path,
    version: crate::cache_version::FileVersion,
    target: &Path,
    is_dwg: bool,
    write: impl FnOnce(&mut std::io::BufWriter<&mut fs::File>) -> Result<(), String>,
    verify: impl FnOnce(&CadDocument) -> Result<(), String>,
) -> Result<(), String> {
    use crate::cache_version::{check_cancelled, FileVersion};
    let path = stage_drawing(target, is_dwg, write, verify)?;
    if !version.same_content(FileVersion::read(source, None)?) || same_target_path(source, target) {
        return Err("InputChanged: original drawing changed during annotation".into());
    }
    check_cancelled()?;
    crate::cache_version::persist_temp_path_with_umask(path, target)
        .map_err(|e| format!("Annotation replace failed: {}", e.error))
}

pub(crate) fn stage_drawing(
    target: &Path,
    is_dwg: bool,
    write: impl FnOnce(&mut std::io::BufWriter<&mut fs::File>) -> Result<(), String>,
    verify: impl FnOnce(&CadDocument) -> Result<(), String>,
) -> Result<tempfile::TempPath, String> {
    use crate::cache_version::check_cancelled;
    use std::io::Write;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("Annotation directory: {e}"))?;
    check_cancelled()?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".cad-review-")
        .suffix(if is_dwg { ".dwg" } else { ".dxf" })
        .tempfile_in(parent)
        .map_err(|e| format!("Annotation temporary file: {e}"))?;
    {
        let mut writer = std::io::BufWriter::new(tmp.as_file_mut());
        write(&mut writer)?;
        writer
            .flush()
            .map_err(|e| format!("Annotation flush: {e}"))?;
    }
    check_cancelled()?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| format!("Annotation sync: {e}"))?;
    let path = tmp.into_temp_path();
    {
        let (reread, probe) =
            crate::load_cad_doc(&path).map_err(|e| format!("Annotation readback failed: {e}"))?;
        if probe.recovered_errors > 0 || probe.skipped_records > 0 || probe.invalid_entities > 0 {
            return Err(format!(
                "Annotation readback failed (recovered={}, skipped={}, invalid={})",
                probe.recovered_errors, probe.skipped_records, probe.invalid_entities
            ));
        }
        verify(&reread)?;
    }
    check_cancelled()?;
    Ok(path)
}

/// Both creation and editing publish only to a new path, even if another writer wins a race.
pub(crate) fn save_new(
    target: &Path,
    dwg: bool,
    doc: &CadDocument,
    verify: impl FnOnce(&CadDocument) -> Result<(), String>,
    check_source: impl FnOnce() -> Result<(), String>,
) -> Result<String, String> {
    let path = stage_native(target, dwg, doc, verify)?;
    publish_new(path, target, check_source)
}

pub(crate) fn stage_native(
    target: &Path,
    dwg: bool,
    doc: &CadDocument,
    verify: impl FnOnce(&CadDocument) -> Result<(), String>,
) -> Result<tempfile::TempPath, String> {
    stage_drawing(
        target,
        dwg,
        |writer| {
            if dwg {
                DwgWriter::write_to_writer(writer, doc).map_err(|e| e.to_string())
            } else {
                DxfWriter::new(doc)
                    .write_to_writer(writer)
                    .map_err(|e| e.to_string())
            }
        },
        verify,
    )
}

pub(crate) fn publish_new(
    path: tempfile::TempPath,
    target: &Path,
    check_source: impl FnOnce() -> Result<(), String>,
) -> Result<String, String> {
    let token = crate::cache_version::FileVersion::read(&path, None)?.token();
    check_source()?;
    crate::cache_version::check_cancelled()?;
    path.persist_noclobber(target)
        .map_err(|e| format!("Drawing publication failed: {}", e.error))?;
    Ok(token)
}
