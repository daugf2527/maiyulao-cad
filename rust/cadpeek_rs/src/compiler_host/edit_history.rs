//! Persistent byte-exact multi-step DWG/DXF undo/redo checkpoint journal (`cad.createHistory` / `cad.openHistory`).
//!
//! Stores verified full-file snapshots (`rev_0000.<ext>`, `rev_0001.<ext>`, ...) alongside an atomic
//! `manifest.json` cursor inside a workspace-confined journal directory. Every `undo()` and `redo()`
//! verifies SHA-256 digests on both the working target and the checkpoint before atomically restoring
//! the exact DWG/DXF bytes (preserving associative reactors, extension dictionaries, dynamic block
//! representations, and handle seeds without lossy inverse-delta approximations).

use crate::CadError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_HISTORY_DRAWING_BYTES: u64 = 512 * 1024 * 1024;
const MAX_HISTORY_REVISIONS: usize = 512;

#[derive(Debug)]
pub(super) struct HistoryOpError {
    pub code: &'static str,
    pub err: CadError,
}

impl HistoryOpError {
    fn new(code: &'static str, err: CadError) -> Self {
        Self { code, err }
    }

    pub(super) fn into_host_json(self) -> String {
        json!({
            "code": self.code,
            "name": "CoachError",
            "message": self.err.message(),
        })
        .to_string()
    }
}

impl From<CadError> for HistoryOpError {
    fn from(err: CadError) -> Self {
        Self {
            code: "COACH_HISTORY_ERROR",
            err,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct HistoryEntry {
    pub rev: usize,
    pub label: String,
    pub file: String,
    pub sha256: String,
    pub bytes: u64,
    pub snapshot_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HistoryManifest {
    format_version: u32,
    ext: String,
    cursor: usize,
    entries: Vec<HistoryEntry>,
}

pub(super) struct HistoryCall<'a> {
    pub action: &'a str,
    pub target_path: &'a Path,
    pub journal_dir: &'a Path,
    pub stage_path: Option<&'a Path>,
    pub opts: Option<&'a Map<String, Value>>,
}

fn validate_drawing_ext(target: &Path) -> Result<String, CadError> {
    let ext = target
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "dwg" | "dxf") {
        return Err(CadError::invalid_args(
            "history target must be a .dwg or .dxf file",
        ));
    }
    Ok(ext)
}

fn sha256_and_size_bounded(path: &Path, max_bytes: u64) -> Result<(String, u64), CadError> {
    let f = File::open(path).map_err(|e| {
        CadError::file_not_found(format!("Failed opening '{}': {e}", path.display()))
    })?;
    let mut reader = f.take(max_bytes + 1);
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            CadError::runtime(format!("Failed reading '{}': {e}", path.display()))
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(CadError::invalid_args(format!(
                "History file '{}' exceeds {} MiB cap",
                path.display(),
                max_bytes / (1024 * 1024)
            )));
        }
        hasher.update(&buf[..n]);
    }
    Ok((hex_lower(&hasher.finalize()), total))
}

fn atomic_copy_file(src: &Path, dst: &Path, max_bytes: u64) -> Result<(String, u64), CadError> {
    let parent = dst.parent().ok_or_else(|| {
        CadError::invalid_args(format!("Invalid destination path '{}'", dst.display()))
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        CadError::runtime(format!("Failed creating directory '{}': {e}", parent.display()))
    })?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| {
        CadError::runtime(format!("Failed creating temp file in '{}': {e}", parent.display()))
    })?;
    let in_file = File::open(src).map_err(|e| {
        CadError::file_not_found(format!("Failed opening '{}': {e}", src.display()))
    })?;
    let mut reader = in_file.take(max_bytes + 1);
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            CadError::runtime(format!("Failed reading '{}': {e}", src.display()))
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(CadError::invalid_args(format!(
                "History file '{}' exceeds {} MiB cap",
                src.display(),
                max_bytes / (1024 * 1024)
            )));
        }
        hasher.update(&buf[..n]);
        tmp.write_all(&buf[..n]).map_err(|e| {
            CadError::runtime(format!("Failed writing staged copy '{}': {e}", dst.display()))
        })?;
    }
    tmp.flush()
        .map_err(|e| CadError::runtime(format!("Failed flushing staged copy: {e}")))?;
    crate::cache_version::persist_temp_path_with_umask(tmp.into_temp_path(), dst)
        .map_err(|e| CadError::runtime(format!("Failed persisting '{}': {}", dst.display(), e.error)))?;
    Ok((hex_lower(&hasher.finalize()), total))
}

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn manifest_path(journal_dir: &Path) -> PathBuf {
    journal_dir.join("manifest.json")
}

fn rev_filename(rev: usize, ext: &str) -> String {
    format!("rev_{rev:04}.{ext}")
}

// A custom journal directory can contain unrelated drawings and subdirectories.
// Never follow links at reserved names or treat a directory as a journal file.
fn journal_file_exists(path: &Path) -> Result<bool, CadError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(CadError::invalid_args(format!(
            "Expected a regular history file at '{}'", path.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(CadError::runtime(format!(
            "Failed checking history file '{}': {e}", path.display()
        ))),
    }
}

fn read_manifest_bounded(journal_dir: &Path) -> Result<HistoryManifest, HistoryOpError> {
    let mp = manifest_path(journal_dir);
    journal_file_exists(&mp)?;
    let f = File::open(&mp).map_err(|e| {
        HistoryOpError::new(
            "COACH_HISTORY_NOT_FOUND",
            CadError::file_not_found(format!(
                "History manifest not found at '{}': {e} (call cad.createHistory first)",
                mp.display()
            )),
        )
    })?;
    let mut data = Vec::new();
    f.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| CadError::runtime(format!("Failed reading history manifest: {e}")))?;
    if data.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(CadError::invalid_args("History manifest exceeds 4 MiB").into());
    }
    let manifest: HistoryManifest = serde_json::from_slice(&data)
        .map_err(|e| CadError::invalid_args(format!("Invalid history manifest JSON: {e}")))?;
    if manifest.format_version != 1
        || !matches!(manifest.ext.as_str(), "dwg" | "dxf")
        || manifest.entries.is_empty()
        || manifest.entries.len() > MAX_HISTORY_REVISIONS
        || manifest.cursor >= manifest.entries.len()
        || manifest.entries.iter().enumerate().any(|(rev, entry)| {
            entry.rev != rev
                || entry.file != rev_filename(rev, &manifest.ext)
                || entry.sha256.len() != 64
                || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        })
    {
        return Err(CadError::invalid_args("Corrupt history manifest cursor or entries").into());
    }
    Ok(manifest)
}

fn write_manifest_atomic(journal_dir: &Path, manifest: &HistoryManifest) -> Result<(), CadError> {
    fs::create_dir_all(journal_dir).map_err(|e| {
        CadError::runtime(format!("Failed creating journal '{}': {e}", journal_dir.display()))
    })?;
    let payload = serde_json::to_vec_pretty(manifest)
        .map_err(|e| CadError::runtime(format!("Failed encoding history manifest: {e}")))?;
    let mut tmp = tempfile::NamedTempFile::new_in(journal_dir)
        .map_err(|e| CadError::runtime(format!("Failed creating manifest temp file: {e}")))?;
    tmp.write_all(&payload)
        .map_err(|e| CadError::runtime(format!("Failed writing manifest temp file: {e}")))?;
    tmp.flush()
        .map_err(|e| CadError::runtime(format!("Failed flushing manifest temp file: {e}")))?;
    let dst = manifest_path(journal_dir);
    crate::cache_version::persist_temp_path_with_umask(tmp.into_temp_path(), &dst)
        .map_err(|e| CadError::runtime(format!("Failed persisting manifest: {}", e.error)))
}

fn verify_target_matches_cursor(
    target_path: &Path,
    manifest: &HistoryManifest,
) -> Result<(), HistoryOpError> {
    let expected = &manifest.entries[manifest.cursor];
    let (actual_sha, _) = sha256_and_size_bounded(target_path, MAX_HISTORY_DRAWING_BYTES)?;
    if actual_sha != expected.sha256 {
        return Err(HistoryOpError::new(
            "COACH_HISTORY_DRIFT",
            CadError::invalid_args(format!(
                "Working drawing '{}' drifted from history revision {} (expected sha256 {}, got {})",
                target_path.display(),
                expected.rev,
                &expected.sha256[..12],
                &actual_sha[..12],
            )),
        ));
    }
    Ok(())
}

fn status_json(manifest: &HistoryManifest) -> Value {
    let cur = &manifest.entries[manifest.cursor];
    let total = manifest.entries.len();
    json!({
        "ok": true,
        "cursor": manifest.cursor,
        "total_revisions": total,
        "can_undo": manifest.cursor > 0,
        "can_redo": manifest.cursor + 1 < total,
        "undo_depth": manifest.cursor,
        "redo_depth": total.saturating_sub(manifest.cursor + 1),
        "current_rev": cur.rev,
        "current_label": cur.label,
        "current_sha256": cur.sha256,
        "snapshot_version": cur.snapshot_version,
        "entries": manifest.entries,
    })
}

fn verified_checkpoint(
    dir: &Path,
    ext: &str,
    entry: &HistoryEntry,
) -> Result<PathBuf, HistoryOpError> {
    let path = dir.join(rev_filename(entry.rev, ext));
    journal_file_exists(&path)?;
    let (sha, bytes) = sha256_and_size_bounded(&path, MAX_HISTORY_DRAWING_BYTES)?;
    if sha != entry.sha256 || bytes != entry.bytes {
        return Err(HistoryOpError::new(
            "COACH_HISTORY_DRIFT",
            CadError::runtime(format!("Checkpoint '{}' failed SHA-256 integrity check", entry.file)),
        ));
    }
    Ok(path)
}

// Validate the entire suffix before replacing even the first checkpoint.
// A reset starts at zero. A branch starts immediately after the cursor.
fn replaced_checkpoints(
    call: &HistoryCall<'_>,
    old: Option<&HistoryManifest>,
    first: usize,
    destination: &Path,
) -> Result<Vec<PathBuf>, HistoryOpError> {
    let mut stale = Vec::new();
    let mut owned = false;
    if let Some(manifest) = old {
        let target = call.target_path.canonicalize()
            .map_err(|e| CadError::runtime(format!("Failed resolving working drawing: {e}")))?;
        for entry in manifest.entries.iter().skip(first) {
            let path = verified_checkpoint(call.journal_dir, &manifest.ext, entry)?;
            if path.canonicalize().map_err(|e| CadError::runtime(e.to_string()))? == target {
                return Err(CadError::invalid_args("Working drawing is itself a history checkpoint").into());
            }
            if path == destination {
                owned = true;
            } else {
                stale.push(path);
            }
        }
    }
    if !owned && journal_file_exists(destination)? {
        return Err(CadError::invalid_args(format!(
            "Refusing to overwrite untracked history file '{}'", destination.display()
        )).into());
    }
    Ok(stale)
}

fn publish_history(
    journal_dir: &Path,
    manifest: &HistoryManifest,
    stale: Vec<PathBuf>,
) -> Result<Value, HistoryOpError> {
    write_manifest_atomic(journal_dir, manifest)?;
    let mut status = status_json(manifest);
    // A cleanup failure must not report an already published edit as uncommitted.
    let mut warnings = Vec::new();
    for path in stale {
        if let Err(e) = fs::remove_file(&path) {
            warnings.push(format!("Failed removing old checkpoint '{}': {e}", path.display()));
        }
    }
    if !warnings.is_empty() {
        status["cleanup_warnings"] = json!(warnings);
    }
    Ok(status)
}

fn init_history(call: &HistoryCall<'_>) -> Result<Value, HistoryOpError> {
    let ext = validate_drawing_ext(call.target_path)?;
    let reset = call
        .opts
        .and_then(|o| o.get("reset"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mp = manifest_path(call.journal_dir);
    let old = if journal_file_exists(&mp)? {
        if !reset {
            return Err(HistoryOpError::new(
                "COACH_HISTORY_EXISTS",
                CadError::invalid_args(format!(
                    "History journal already exists at '{}' (use cad.openHistory or pass {{ reset: true }})",
                    call.journal_dir.display()
                )),
            ));
        }
        Some(read_manifest_bounded(call.journal_dir)?)
    } else {
        None
    };
    let snap_ver = crate::cache_version::FileVersion::read(call.target_path, None)?.token();
    let rev0_name = rev_filename(0, &ext);
    let rev0_path = call.journal_dir.join(&rev0_name);
    let stale = replaced_checkpoints(call, old.as_ref(), 0, &rev0_path)?;
    let (sha256, bytes) =
        atomic_copy_file(call.target_path, &rev0_path, MAX_HISTORY_DRAWING_BYTES)?;
    let label = call
        .opts
        .and_then(|o| o.get("label"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("initial")
        .to_owned();
    let manifest = HistoryManifest {
        format_version: 1,
        ext,
        cursor: 0,
        entries: vec![HistoryEntry {
            rev: 0,
            label,
            file: rev0_name,
            sha256,
            bytes,
            snapshot_version: snap_ver,
        }],
    };
    publish_history(call.journal_dir, &manifest, stale)
}

fn prepare_step(call: &HistoryCall<'_>) -> Result<Value, HistoryOpError> {
    let manifest = read_manifest_bounded(call.journal_dir)?;
    verify_target_matches_cursor(call.target_path, &manifest)?;
    let next_rev = manifest.cursor.saturating_add(1);
    if next_rev >= MAX_HISTORY_REVISIONS {
        return Err(CadError::invalid_args(format!(
            "History exceeded maximum revisions ({MAX_HISTORY_REVISIONS})"
        ))
        .into());
    }
    let stage_name = format!("stage_{next_rev:04}.{}", manifest.ext);
    let stage_file = call.journal_dir.join(&stage_name);
    if journal_file_exists(&stage_file)? {
        return Err(CadError::invalid_args(format!(
            "Refusing to overwrite existing history stage '{}'", stage_file.display()
        )).into());
    }
    Ok(json!({
        "ok": true,
        "base_rev": manifest.cursor,
        "next_rev": next_rev,
        "stage_file": stage_name,
        "stage_path": stage_file.to_string_lossy(),
    }))
}

fn finalize_step(call: &HistoryCall<'_>) -> Result<Value, HistoryOpError> {
    let mut manifest = read_manifest_bounded(call.journal_dir)?;
    verify_target_matches_cursor(call.target_path, &manifest)?;
    let base_rev = call
        .opts
        .and_then(|o| o.get("baseRev"))
        .and_then(Value::as_u64)
        .map(|v| v as usize)
        .unwrap_or(manifest.cursor);
    if base_rev != manifest.cursor {
        return Err(HistoryOpError::new(
            "COACH_HISTORY_DRIFT",
            CadError::invalid_args("History cursor changed while staging edit step"),
        ));
    }
    let stage_path = call.stage_path.ok_or_else(|| {
        CadError::invalid_args("finalizeStep requires stagePath")
    })?;
    let next_rev = manifest.cursor + 1;
    let rev_name = rev_filename(next_rev, &manifest.ext);
    let rev_path = call.journal_dir.join(&rev_name);
    let stale = replaced_checkpoints(call, Some(&manifest), next_rev, &rev_path)?;
    manifest.entries.truncate(next_rev);
    let (sha256, bytes) = atomic_copy_file(stage_path, &rev_path, MAX_HISTORY_DRAWING_BYTES)?;
    let _ = fs::remove_file(stage_path);
    let (target_sha, _) = atomic_copy_file(&rev_path, call.target_path, MAX_HISTORY_DRAWING_BYTES)?;
    if target_sha != sha256 {
        return Err(CadError::runtime("Target hash mismatch after history publish").into());
    }
    let snap_ver = crate::cache_version::FileVersion::read(call.target_path, None)?.token();
    let label = call
        .opts
        .and_then(|o| o.get("label"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("step_{next_rev}"));
    manifest.entries.push(HistoryEntry {
        rev: next_rev,
        label,
        file: rev_name,
        sha256,
        bytes,
        snapshot_version: snap_ver,
    });
    manifest.cursor = next_rev;
    publish_history(call.journal_dir, &manifest, stale)
}

fn switch_cursor(call: &HistoryCall<'_>, delta: isize) -> Result<Value, HistoryOpError> {
    let mut manifest = read_manifest_bounded(call.journal_dir)?;
    verify_target_matches_cursor(call.target_path, &manifest)?;
    let new_cursor = if delta < 0 {
        if manifest.cursor == 0 {
            return Err(HistoryOpError::new(
                "COACH_NOTHING_TO_UNDO",
                CadError::invalid_args("Already at initial revision 0; nothing to undo"),
            ));
        }
        manifest.cursor - 1
    } else {
        if manifest.cursor + 1 >= manifest.entries.len() {
            return Err(HistoryOpError::new(
                "COACH_NOTHING_TO_REDO",
                CadError::invalid_args("Already at latest revision; nothing to redo"),
            ));
        }
        manifest.cursor + 1
    };
    let rev_path = verified_checkpoint(call.journal_dir, &manifest.ext, &manifest.entries[new_cursor])?;
    atomic_copy_file(&rev_path, call.target_path, MAX_HISTORY_DRAWING_BYTES)?;
    let snap_ver = crate::cache_version::FileVersion::read(call.target_path, None)?.token();
    manifest.entries[new_cursor].snapshot_version = snap_ver;
    manifest.cursor = new_cursor;
    write_manifest_atomic(call.journal_dir, &manifest)?;
    Ok(status_json(&manifest))
}

pub(super) fn dispatch_history_op(call: HistoryCall<'_>) -> Result<Value, HistoryOpError> {
    match call.action {
        "init" => init_history(&call),
        "open" | "status" => {
            let manifest = read_manifest_bounded(call.journal_dir)?;
            verify_target_matches_cursor(call.target_path, &manifest)?;
            Ok(status_json(&manifest))
        }
        "prepareStep" => prepare_step(&call),
        "finalizeStep" => finalize_step(&call),
        "abortStep" => {
            if let Some(sp) = call.stage_path {
                if sp.exists() {
                    let _ = fs::remove_file(sp);
                }
            }
            Ok(json!({ "ok": true, "aborted": true }))
        }
        "undo" => switch_cursor(&call, -1),
        "redo" => switch_cursor(&call, 1),
        other => Err(CadError::invalid_args(format!("Unknown historyOp action '{other}'")).into()),
    }
}
