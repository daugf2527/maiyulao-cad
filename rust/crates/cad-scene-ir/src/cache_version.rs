//! L2+ snapshot-version verification facade over [`cad_runtime::cache_version`].
//!
//! All core content-verified file versioning, LRU budget caching, cancellation checks,
//! per-key locking, and umask-preserving atomic persistence live in `cad-runtime`; only
//! the request/scene-aware snapshot verification wrappers remain here until `scene_ir`
//! and `doc_loader` move in Step 3.

use std::path::Path;

use crate::error_classify::CadError;

pub use cad_runtime::cache_version::*;

/// Typed variant of [`verify_file_snapshot_version`].
pub fn verify_file_snapshot_version_typed(
    path: &Path,
    expected: Option<&str>,
) -> Result<String, CadError> {
    let Some(exp) = expected.map(str::trim).filter(|s| !s.is_empty()) else {
        return crate::scene_ir::drawing_snapshot_version(path).map_err(CadError::from);
    };
    let (actual, legacy) = crate::scene_ir::drawing_identity(path).map_err(CadError::from)?;
    accept_expected(exp, actual, legacy.as_deref())
}

/// Compute (and optionally verify) the document identity (`doc_id`) for lossless cursor
/// pagination. Rejects pagination across edits to the host drawing OR any recursively
/// referenced XREF (including newly appearing/disappearing XREFs or sandbox policy changes).
/// A v1 token issued for a drawing with XREFs is still accepted while
/// `doc_identity::ACCEPTS_LEGACY_V1_CURSORS` holds.
pub fn verify_file_snapshot_version(
    path: &Path,
    expected: Option<&str>,
) -> Result<String, String> {
    verify_file_snapshot_version_typed(path, expected).map_err(String::from)
}

/// Typed variant of [`verify_request_snapshot_version`].
pub fn verify_request_snapshot_version_typed(
    path: &Path,
    expected: Option<&str>,
) -> Result<String, CadError> {
    let Some((actual, legacy)) = crate::doc_loader::request_identity(&path.to_string_lossy()) else {
        return verify_file_snapshot_version_typed(path, expected);
    };
    match expected.map(str::trim).filter(|s| !s.is_empty()) {
        Some(exp) => accept_expected(exp, actual, legacy.as_deref()),
        None => Ok(actual),
    }
}

/// Same contract as [`verify_file_snapshot_version`], answered from the identity already
/// recorded for this path string in the current request when there is one.
pub fn verify_request_snapshot_version(
    path: &Path,
    expected: Option<&str>,
) -> Result<String, String> {
    verify_request_snapshot_version_typed(path, expected).map_err(String::from)
}

/// The current request's `doc_id` for `path`, derived when none is recorded yet; `None`
/// when no identity can be derived.
pub fn request_doc_id_or_derive(path: &str) -> Option<String> {
    verify_request_snapshot_version_typed(Path::new(path), None).ok()
}
