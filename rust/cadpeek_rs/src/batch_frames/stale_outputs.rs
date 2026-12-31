//! Reconcile the previous split-frame manifest with a completed export (#1447).
//! Never scan the directory or pass a manifest-supplied path to remove_file.

use super::{frame_stem, SplitFramesOutcome};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

// A prior report may include tables and long notes. Bound the optional cleanup read independently
// of the drawing budget. Above this limit keep every old output and report incomplete cleanup.
const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Deserialize)]
struct Previous {
    out_dir: PathBuf,
    frames_json_path: PathBuf,
    combined_pdf_path: Option<PathBuf>,
    items: Vec<Sheet>,
}

#[derive(Deserialize)]
struct Sheet {
    index: usize,
    drawing_no: Option<String>,
    drawing_title: Option<String>,
    jpg_path: Option<PathBuf>,
    png_path: Option<PathBuf>,
    pdf_path: Option<PathBuf>,
}

fn previous(root: &Path) -> io::Result<Option<Previous>> {
    let path = root.join("frames.json");
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    if !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let old: Previous = serde_json::from_slice(&bytes)?;
    // The CAD directory can contain a copy of another directory's manifest.
    if old.items.len() > super::MAX_KEPT_FRAMES
        || old.frames_json_path != old.out_dir.join("frames.json")
        || !crate::writeback::same_target_path(&old.out_dir, root)
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(old))
}

fn remove_regular(path: &Path, current: &HashSet<&Path>) -> io::Result<()> {
    if current.contains(path) {
        return Ok(());
    }
    let old = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !old.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // A case-only rename can mean either two distinct files or one current output.
    // Retire the old spelling only when we can prove that the files differ.
    if let Some(other) = current
        .iter()
        .find(|p| p.as_os_str().eq_ignore_ascii_case(path.as_os_str()))
    {
        let new = fs::symlink_metadata(other)?;
        if !new.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (old.dev(), old.ino()) == (new.dev(), new.ino()) {
                return Ok(());
            }
        }
        #[cfg(not(unix))]
        {
            if path.canonicalize()? == other.canonicalize()? {
                return Ok(());
            }
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    fs::remove_file(path)
}

fn cleanup(root: &Path, old: Previous, new: &SplitFramesOutcome) -> bool {
    let current: HashSet<_> = new
        .items
        .iter()
        .flat_map(|item| [&item.jpg_path, &item.png_path, &item.pdf_path])
        .chain([&new.combined_pdf_path])
        .filter_map(|s| s.as_deref().map(Path::new))
        .collect();
    let mut complete = true;
    let mut retire = |listed: Option<PathBuf>, name: &str| {
        let Some(listed) = listed else { return };
        if listed != old.out_dir.join(name) {
            complete = false;
            return;
        }
        complete &= remove_regular(&root.join(name), &current).is_ok();
    };
    for item in old.items {
        let stem = frame_stem(
            item.index,
            item.drawing_no.as_deref(),
            item.drawing_title.as_deref(),
        );
        retire(item.jpg_path, &format!("{stem}.jpg"));
        retire(item.png_path, &format!("{stem}.png"));
        retire(item.pdf_path, &format!("{stem}.pdf"));
    }
    retire(old.combined_pdf_path, "frames_all.pdf");
    complete
}

/// Publish the replacement manifest before retiring anything. A failed write leaves old files
/// alone. If cleanup was incomplete, persist the same warning that callers receive.
pub(super) fn publish(
    root: &Path,
    outcome: &mut SplitFramesOutcome,
) -> Result<(), crate::CadError> {
    let prior = previous(root);
    write_manifest(outcome)?;
    let complete = match prior {
        Ok(Some(old)) => cleanup(root, old, outcome),
        Ok(None) => true,
        Err(_) => false,
    };
    if !complete {
        let mut degradation = cad_kernel::DegradationMeta::new();
        degradation.push("stale_frame_cleanup_incomplete");
        outcome.degradation = Some(degradation);
        write_manifest(outcome)?;
    }
    Ok(())
}

fn write_manifest(outcome: &SplitFramesOutcome) -> Result<(), crate::CadError> {
    let json_text = serde_json::to_string_pretty(outcome)
        .map_err(|e| crate::CadError::from(format!("Failed serializing frames.json: {e}")))?;
    fs::write(&outcome.frames_json_path, json_text)
        .map_err(|e| crate::CadError::from(format!("Failed writing frames.json: {e}")))
}
