//! Reconcile the previous split-frame manifest with the export that replaces it (#1447).
//! Never scan the directory or pass a manifest-supplied path to remove_file: only names rebuilt
//! from the previous manifest's frame fields, or carried-forward names that this exporter could
//! have written, are joined onto the current output directory.
//!
//! A previous output is retired only once its replacement exists. While the export failed
//! (`ok == false`, including a batch whose shared prepare failed), or while the frame that owned
//! the file failed to re-render, the file stays and is listed in `previous_outputs.retained`, so
//! a later successful export still knows to retire it.

use super::{frame_stem, PreviousOutputs, SplitFramesOutcome, MAX_KEPT_FRAMES};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

// A prior report may include tables and long notes. Bound the optional cleanup read independently
// of the drawing budget. Above this limit keep every old output and report it as unverified.
const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;
const COMBINED_PDF: &str = "frames_all.pdf";
const OUTPUT_EXTS: [&str; 3] = ["jpg", "png", "pdf"];
/// Every name one export can own: one file per format for each kept frame, plus the combined PDF.
const MAX_RETAINED: usize = MAX_KEPT_FRAMES * OUTPUT_EXTS.len() + 1;

#[derive(Deserialize)]
struct Previous {
    out_dir: PathBuf,
    frames_json_path: PathBuf,
    combined_pdf_path: Option<PathBuf>,
    items: Vec<Sheet>,
    #[serde(default)]
    previous_outputs: Option<Carried>,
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

#[derive(Deserialize)]
struct Carried {
    #[serde(default)]
    retained: Vec<PathBuf>,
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
    let carried = old.previous_outputs.as_ref().map_or(0, |c| c.retained.len());
    // The CAD directory can contain a copy of another directory's manifest.
    if old.items.len() > MAX_KEPT_FRAMES
        || carried > MAX_RETAINED
        || old.frames_json_path != old.out_dir.join("frames.json")
        || !crate::writeback::same_target_path(&old.out_dir, root)
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(old))
}

/// Name and owning frame of a carried-forward path, accepted only when this exporter writes that
/// exact name: `frames_all.pdf` or `frame_<NN>_<sanitized hint>.<jpg|png|pdf>`.
fn carried_name(listed: &Path) -> Option<(String, Option<usize>)> {
    let name = listed.file_name()?.to_str()?;
    if name == COMBINED_PDF {
        return Some((name.to_owned(), None));
    }
    let (stem, ext) = name.rsplit_once('.')?;
    let (index, hint) = stem.strip_prefix("frame_")?.split_once('_')?;
    if !OUTPUT_EXTS.contains(&ext) || !index.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let index: usize = index.parse().ok()?;
    (frame_stem(index, Some(hint), None) == stem).then(|| (name.to_owned(), Some(index)))
}

/// Whether `path` is still on disk as a previous output that the current manifest does not list.
/// It is removed first when `retire` holds. An error means it could not be proven safe to remove.
fn still_stale(path: &Path, current: &HashSet<&Path>, retire: bool) -> io::Result<bool> {
    if current.contains(path) {
        return Ok(false);
    }
    let old = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !old.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // A case-only rename can mean either two distinct files or one current output.
    // Treat the old spelling as stale only when we can prove that the files differ.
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
                return Ok(false);
            }
        }
        #[cfg(not(unix))]
        {
            if path.canonicalize()? == other.canonicalize()? {
                return Ok(false);
            }
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    if retire {
        fs::remove_file(path)?;
    }
    Ok(!retire)
}

fn reconcile(
    root: &Path,
    old: Previous,
    new: &SplitFramesOutcome,
    combined_failed: bool,
) -> PreviousOutputs {
    let current: HashSet<_> = new
        .items
        .iter()
        .flat_map(|item| [&item.jpg_path, &item.png_path, &item.pdf_path])
        .chain([&new.combined_pdf_path])
        .filter_map(|s| s.as_deref().map(Path::new))
        .collect();
    // A frame that failed this time has no replacement; its previous file is still the newest.
    let failed: HashSet<usize> = new
        .items
        .iter()
        .filter(|item| item.error.is_some())
        .map(|item| item.index)
        .collect();
    let mut report = PreviousOutputs::default();
    let mut owned: Vec<(PathBuf, String, Option<usize>)> = Vec::new();
    for item in old.items {
        let stem = frame_stem(
            item.index,
            item.drawing_no.as_deref(),
            item.drawing_title.as_deref(),
        );
        let listed = [item.jpg_path, item.png_path, item.pdf_path];
        for (ext, listed) in OUTPUT_EXTS.into_iter().zip(listed) {
            if let Some(listed) = listed {
                owned.push((listed, format!("{stem}.{ext}"), Some(item.index)));
            }
        }
    }
    if let Some(listed) = old.combined_pdf_path {
        owned.push((listed, COMBINED_PDF.to_owned(), None));
    }
    for listed in old.previous_outputs.map(|c| c.retained).unwrap_or_default() {
        match carried_name(&listed) {
            Some((name, frame)) => owned.push((listed, name, frame)),
            None => report.unverified = true,
        }
    }
    let mut seen = HashSet::new();
    for (listed, name, frame) in owned {
        // A foreign path must not authorize touching its local namesake.
        if listed != old.out_dir.join(&name) {
            report.unverified = true;
            continue;
        }
        if !seen.insert(name.clone()) {
            continue;
        }
        let replaced = match frame {
            Some(index) => !failed.contains(&index),
            None => !combined_failed,
        };
        let path = root.join(&name);
        if still_stale(&path, &current, new.ok && replaced).unwrap_or(true) {
            report.retained.push(path.to_string_lossy().into_owned());
        }
    }
    report
}

/// Publish the replacement manifest before touching anything. A failed write leaves old files
/// alone. Whatever stays behind is then recorded in the same manifest that callers receive.
pub(super) fn publish(
    root: &Path,
    outcome: &mut SplitFramesOutcome,
    combined_failed: bool,
) -> Result<(), crate::CadError> {
    let prior = previous(root);
    write_manifest(outcome)?;
    let report = match prior {
        Ok(Some(old)) => reconcile(root, old, outcome, combined_failed),
        Ok(None) => PreviousOutputs::default(),
        Err(_) => PreviousOutputs {
            retained: Vec::new(),
            unverified: true,
        },
    };
    if report.unverified || !report.retained.is_empty() {
        outcome.previous_outputs = Some(report);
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
