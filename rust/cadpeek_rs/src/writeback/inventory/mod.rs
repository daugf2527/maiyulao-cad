//! Compare native records with the unedited source and the intended output separately.
//! An intentional deletion is allowed. A loss during document construction is not.
mod raw;
use crate::CadError;
use acadrust::{io::dwg::DwgReadOptions, CadDocument, DwgReader, DxfVersion};
use std::{fs, path::Path};

pub(crate) fn before_edit(path: &Path, doc: &CadDocument, dwg: bool) -> Result<(), CadError> {
    super::check_encoding(doc, dwg)?;
    if dwg {
        source(path, doc)?;
    }
    Ok(())
}

pub(crate) fn source(path: &Path, doc: &CadDocument) -> Result<(), CadError> {
    check(path, doc, true)
}

pub(super) fn staged(path: &Path, doc: &CadDocument) -> Result<(), CadError> {
    check(path, doc, false)
}

fn check(path: &Path, doc: &CadDocument, source: bool) -> Result<(), CadError> {
    // Pre-R13 uses entity streams rather than the object/handle sections.
    if doc.dwg_source_version != Some(doc.version) || doc.version < DxfVersion::AC1012 {
        return Ok(());
    }
    crate::cache_version::check_cancelled_typed()?;
    let stage = if source { "source" } else { "staged" };
    let loss = |why: String| CadError::lossy_write_refused(format!("DWG {stage} inventory: {why}"));
    let size = fs::metadata(path).map_err(|e| loss(e.to_string()))?.len();
    let _budget = crate::memory_budget::reading(size, true)?;
    let limit = cad_runtime::runtime_config::RuntimeConfig::from_env().max_dwg_decompressed_bytes();
    let options = DwgReadOptions::failsafe().with_max_decompressed_bytes(limit);
    let input =
        DwgReader::from_file_with_options(path, options).map_err(|e| loss(e.to_string()))?;
    let removed = if source {
        doc.recomposed_layer_handles()
    } else {
        &[]
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        raw::verify(input, doc, removed, source)
    }))
    .map_err(|_| loss("record decoding failed".into()))?
    .map_err(|e| loss(e.message().to_owned()))?;
    crate::cache_version::check_cancelled_typed()
}
