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
/// [`previous`] rejects a manifest that carries more, so [`reconcile_entries`] never writes more.
const MAX_RETAINED: usize = MAX_KEPT_FRAMES * OUTPUT_EXTS.len() + 1;
/// Symlink hops [`write_json_atomic`] follows before giving up, like the kernel's SYMLOOP_MAX.
const MAX_SYMLINK_HOPS: usize = 40;

#[derive(Clone, Deserialize)]
struct Previous {
    out_dir: PathBuf,
    frames_json_path: PathBuf,
    combined_pdf_path: Option<PathBuf>,
    items: Vec<Sheet>,
    #[serde(default)]
    previous_outputs: Option<Carried>,
}

#[derive(Clone, Deserialize)]
struct Sheet {
    index: usize,
    drawing_no: Option<String>,
    drawing_title: Option<String>,
    jpg_path: Option<PathBuf>,
    png_path: Option<PathBuf>,
    pdf_path: Option<PathBuf>,
}

#[derive(Clone, Deserialize)]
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

fn reconcile_entries(
    root: &Path,
    old: &Previous,
    new: &SplitFramesOutcome,
    retire_policy: Option<bool>,
) -> PreviousOutputs {
    let current: HashSet<_> = new
        .items
        .iter()
        .flat_map(|item| [&item.jpg_path, &item.png_path, &item.pdf_path])
        .chain([&new.combined_pdf_path])
        .filter_map(|s| s.as_deref().map(Path::new))
        .collect();
    let mut report = PreviousOutputs::default();
    let mut owned: Vec<(PathBuf, String, Option<usize>)> = Vec::new();
    for item in &old.items {
        let stem = frame_stem(
            item.index,
            item.drawing_no.as_deref(),
            item.drawing_title.as_deref(),
        );
        let listed = [&item.jpg_path, &item.png_path, &item.pdf_path];
        for (ext, listed) in OUTPUT_EXTS.into_iter().zip(listed) {
            if let Some(listed) = listed {
                owned.push((listed.clone(), format!("{stem}.{ext}"), Some(item.index)));
            }
        }
    }
    // Only `<out_dir>/frames_all.pdf` is written by the split exporter. A combined PDF elsewhere
    // is a caller-chosen `export_pdf_path` (older MCP/CAD manifests stored it here), which the
    // split never owned: it is neither retired nor a reason to distrust the rest of the manifest.
    if let Some(listed) = old
        .combined_pdf_path
        .as_ref()
        .filter(|listed| **listed == old.out_dir.join(COMBINED_PDF))
    {
        owned.push((listed.clone(), COMBINED_PDF.to_owned(), None));
    }
    for listed in old.previous_outputs.as_ref().map(|c| c.retained.as_slice()).unwrap_or(&[]) {
        match carried_name(listed) {
            Some((name, frame)) => owned.push((listed.clone(), name, frame)),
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
        // `new.ok` already requires every frame to have rendered (a frame that failed has no
        // replacement, so its previous file is still the newest). The combined PDF is the one
        // output that can fail while `ok` holds: beside a custom `export_pdf_path` it is optional.
        let retire = match retire_policy {
            Some(combined_failed) => new.ok && (frame.is_some() || !combined_failed),
            None => false,
        };
        let path = root.join(&name);
        if still_stale(&path, &current, retire).unwrap_or(true) {
            report.retained.push(path.to_string_lossy().into_owned());
        }
    }
    // Repeated failed exports that rename sheets can leave more stale files than one manifest may
    // carry. Writing them all would make the next read reject this manifest and orphan every one,
    // so keep the newest names (the previous export's own outputs come first) and flag the rest.
    if report.retained.len() > MAX_RETAINED {
        report.retained.truncate(MAX_RETAINED);
        report.unverified = true;
    }
    report
}

/// Atomically persist the replacement manifest with every still-owned stale file *before*
/// deleting anything. A crash or failed second write keeps full ownership records on disk;
/// the next export safely skips already-deleted entries (`NotFound`).
pub(super) fn publish(
    root: &Path,
    outcome: &mut SplitFramesOutcome,
    combined_failed: bool,
) -> Result<(), crate::CadError> {
    let prior = previous(root);
    let recorded = match &prior {
        Ok(Some(old)) => reconcile_entries(root, old, outcome, None),
        Ok(None) => PreviousOutputs::default(),
        Err(_) => PreviousOutputs {
            retained: Vec::new(),
            unverified: true,
        },
    };
    if recorded.unverified || !recorded.retained.is_empty() {
        outcome.previous_outputs = Some(recorded.clone());
    }
    write_manifest(outcome)?;
    if let Ok(Some(old)) = prior {
        let after = reconcile_entries(root, &old, outcome, Some(combined_failed));
        if after != recorded {
            outcome.previous_outputs = if after.unverified || !after.retained.is_empty() {
                Some(after)
            } else {
                None
            };
            write_manifest(outcome)?;
        }
    }
    Ok(())
}

fn write_manifest(outcome: &SplitFramesOutcome) -> Result<(), crate::CadError> {
    let json_text = serde_json::to_string_pretty(outcome)
        .map_err(|e| crate::CadError::from(format!("Failed serializing frames.json: {e}")))?;
    write_json_atomic(Path::new(&outcome.frames_json_path), &json_text)
        .map_err(|e| crate::CadError::from(format!("Failed writing frames.json: {e}")))
}

/// Replace `target` with `json_text` through a synced sibling temp file and a rename, so a crash
/// or a full disk leaves either the previous manifest or the new one, never a truncated file that
/// the next export could only report as `unverified`. Every rewrite of a split-frame manifest
/// after [`publish`] (CAD export sync, MCP twin) goes through here.
///
/// Like the `fs::write` it replaced, it writes through a symlinked `target` (the rename lands on
/// the link's final target, so the link survives) and, on Unix, keeps an existing file's mode.
pub(crate) fn write_json_atomic(target: &Path, json_text: &str) -> io::Result<()> {
    use std::io::Write;
    let target = resolve_symlinks(target)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = tempfile::Builder::new();
    // A new manifest gets the mode `fs::write` gave it (0o666 minus umask), not tempfile's 0o600.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    let mut tmp = builder.tempfile_in(parent)?;
    // An existing manifest keeps its own mode, as the in-place `fs::write` left it.
    #[cfg(unix)]
    if let Some(mode) = fs::metadata(&target)
        .ok()
        .filter(|meta| meta.is_file())
        .map(|meta| meta.permissions())
    {
        tmp.as_file().set_permissions(mode)?;
    }
    tmp.write_all(json_text.as_bytes())?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(&target).map_err(|e| e.error)?;
    Ok(())
}

/// Follow `path` through any chain of symlinks to the file a write through it would reach. A
/// dangling link resolves to its missing target, which the write then creates, as `fs::write` does.
fn resolve_symlinks(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = fs::read_link(&path)?;
                // `join` keeps an absolute link target as is.
                path = match path.parent() {
                    Some(dir) => dir.join(link),
                    None => link,
                };
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => return Ok(path),
        }
    }
    Err(io::Error::other("too many levels of symbolic links"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch_frames::{DesignNoteCounts, FrameInfo, SplitFrameExportItem};

    fn sample_outcome(root: &Path, ok: bool, error: Option<&str>, drawing_no: &str) -> SplitFramesOutcome {
        let stem = frame_stem(1, Some(drawing_no), None);
        let pdf = root.join(format!("{stem}.pdf"));
        let bbox = [0.0, 0.0, 100.0, 100.0];
        let frame = FrameInfo {
            index: 1,
            bbox,
            width: 100.0,
            height: 100.0,
            aspect_ratio: 1.0,
            source: "rect".to_owned(),
            layer: "0".to_owned(),
            drawing_no: Some(drawing_no.to_owned()),
            drawing_no_source: None,
            drawing_no_confidence: None,
            drawing_title: None,
            text_count: 0,
            table_count: 0,
            dims_count: 0,
            table_titles: Vec::new(),
            table_indices: Vec::new(),
            design_notes: Vec::new(),
            design_note_indices: Vec::new(),
            design_note_counts: DesignNoteCounts::default(),
            inferred_scale: None,
            sub_views: Vec::new(),
            sub_views_truncated: false,
            total_sub_views_detected: 0,
            title_block: None,
        };
        SplitFramesOutcome {
            ok,
            file: "sample.dxf".to_owned(),
            out_dir: root.to_string_lossy().into_owned(),
            active_layout: "Model".to_owned(),
            ucs_deg: 0.0,
            frame_count: 1,
            total_frames_detected: 1,
            frames_truncated: false,
            frame_review_candidates: Vec::new(),
            frames_json_path: root.join("frames.json").to_string_lossy().into_owned(),
            combined_pdf_path: Some(root.join(COMBINED_PDF).to_string_lossy().into_owned()),
            pdf_missing_glyphs: None,
            pdf_degraded_reasons: Vec::new(),
            previous_outputs: None,
            items: vec![SplitFrameExportItem {
                index: 1,
                bbox,
                padded_bbox: bbox,
                drawing_no: Some(drawing_no.to_owned()),
                drawing_title: None,
                text_count: 0,
                table_count: 0,
                jpg_path: None,
                png_path: None,
                pdf_path: error.is_none().then(|| pdf.to_string_lossy().into_owned()),
                cad_path: None,
                error: error.map(str::to_owned),
                raster_degraded_reasons: Vec::new(),
                frame,
            }],
        }
    }

    #[test]
    fn publish_records_retained_ownership_before_deletion_and_persists_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let old_pdf = root.join(format!("{}.pdf", frame_stem(1, Some("A1"), None)));
        let combined = root.join(COMBINED_PDF);
        fs::write(&old_pdf, b"old").unwrap();
        fs::write(&combined, b"combo").unwrap();

        let mut first = sample_outcome(root, true, None, "A1");
        publish(root, &mut first, false).unwrap();

        // Pre-delete pass (`retire_policy = None`) must record every still-owned stale file
        // while leaving it untouched on disk so a crash before/during the second write loses none.
        let prior = previous(root).unwrap().unwrap();
        let mut next = sample_outcome(root, true, None, "A2");
        let pre = reconcile_entries(root, &prior, &next, None);
        assert!(pre.retained.contains(&old_pdf.to_string_lossy().into_owned()));
        assert!(old_pdf.is_file(), "retire_policy=None must not delete old output");

        // Replace `old_pdf` is kept when the re-export fails; manifest is written atomically.
        let mut failed = sample_outcome(root, false, Some("boom"), "A2");
        publish(root, &mut failed, true).unwrap();
        assert!(old_pdf.is_file());
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("frames.json")).unwrap()).unwrap();
        assert!(saved["previous_outputs"]["retained"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(old_pdf.to_string_lossy().as_ref())));
        let leftovers: Vec<_> = fs::read_dir(root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp staging files leaked: {leftovers:?}");

        // A later successful export retires the old file and clears `previous_outputs`.
        let new_pdf = root.join(format!("{}.pdf", frame_stem(1, Some("A2"), None)));
        fs::write(&new_pdf, b"new").unwrap();
        publish(root, &mut next, false).unwrap();
        assert!(!old_pdf.exists(), "stale file should be retired after replacement");
        assert!(new_pdf.is_file());
        let saved_after: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("frames.json")).unwrap()).unwrap();
        assert!(saved_after.get("previous_outputs").is_none());
    }

    #[test]
    fn combined_pdf_outside_out_dir_is_neither_owned_nor_unverified() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("out");
        fs::create_dir(&root).unwrap();
        let custom = dir.path().join("bundle.pdf");
        let unclaimed = root.join(COMBINED_PDF);
        let frame_pdf = root.join(format!("{}.pdf", frame_stem(1, Some("C1"), None)));
        for path in [&custom, &unclaimed, &frame_pdf] {
            fs::write(path, b"x").unwrap();
        }
        // An older CAD/MCP rewrite stored the caller's export_pdf_path as combined_pdf_path.
        let mut legacy = sample_outcome(&root, true, None, "C1");
        legacy.combined_pdf_path = Some(custom.to_string_lossy().into_owned());
        fs::write(root.join("frames.json"), serde_json::to_vec(&legacy).unwrap()).unwrap();

        let mut next = sample_outcome(&root, true, None, "C1");
        next.combined_pdf_path = None;
        publish(&root, &mut next, false).unwrap();
        assert!(next.previous_outputs.is_none(), "custom combined PDF must not mark unverified");
        assert!(custom.is_file(), "a caller-chosen PDF is never retired");
        assert!(unclaimed.is_file(), "no record owned frames_all.pdf, so it stays");
        assert!(frame_pdf.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn atomic_manifest_write_keeps_the_mode_a_plain_write_gives() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let plain = dir.path().join("plain.json");
        fs::write(&plain, b"{}").unwrap();
        let target = dir.path().join("frames.json");
        write_json_atomic(&target, "{}").unwrap();
        assert_eq!(mode(target.as_path()), mode(plain.as_path()));
        write_json_atomic(&target, "{\"a\":1}").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{\"a\":1}");
        assert_eq!(mode(target.as_path()), mode(plain.as_path()));
    }

    #[test]
    fn failed_exports_never_write_more_retained_entries_than_the_next_read_accepts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let template = sample_outcome(root, true, None, "X");
        // The previous export kept every frame, one file per format, and already carried a full
        // set of retained names from an even earlier export with different sheet numbers.
        let mut old = template.clone();
        old.items = (1..=MAX_KEPT_FRAMES)
            .map(|index| {
                let stem = frame_stem(index, Some("OLD"), None);
                let mut item = template.items[0].clone();
                item.index = index;
                item.drawing_no = Some("OLD".to_owned());
                let path = |ext: &str| {
                    let path = root.join(format!("{stem}.{ext}"));
                    fs::write(&path, b"x").unwrap();
                    Some(path.to_string_lossy().into_owned())
                };
                item.jpg_path = path("jpg");
                item.png_path = path("png");
                item.pdf_path = path("pdf");
                item
            })
            .collect();
        fs::write(root.join(COMBINED_PDF), b"x").unwrap();
        let carried: Vec<String> = (1..=MAX_RETAINED)
            .map(|n| {
                let path = root.join(format!("{}.pdf", frame_stem(n, Some("OLDER"), None)));
                fs::write(&path, b"x").unwrap();
                path.to_string_lossy().into_owned()
            })
            .collect();
        old.previous_outputs = Some(PreviousOutputs {
            retained: carried,
            unverified: false,
        });
        fs::write(root.join("frames.json"), serde_json::to_vec(&old).unwrap()).unwrap();
        assert!(previous(root).unwrap().is_some());

        // Renamed sheets fail again: nothing may be retired, and everything still on disk is stale.
        let mut failed = sample_outcome(root, false, Some("boom"), "NEW");
        publish(root, &mut failed, true).unwrap();
        let report = failed.previous_outputs.clone().unwrap();
        assert_eq!(report.retained.len(), MAX_RETAINED);
        assert!(report.unverified, "untracked stale files must be reported");
        let newest = root.join(format!("{}.jpg", frame_stem(1, Some("OLD"), None)));
        assert_eq!(report.retained[0], newest.to_string_lossy());
        assert!(newest.is_file());

        // The manifest it wrote must still be readable, so the next export can retire those files.
        assert!(previous(root).unwrap().is_some(), "own manifest rejected on the next read");
        let mut next = sample_outcome(root, true, None, "NEW");
        fs::write(root.join(format!("{}.pdf", frame_stem(1, Some("NEW"), None))), b"new").unwrap();
        publish(root, &mut next, false).unwrap();
        assert!(!newest.exists(), "a tracked stale file is retired after a successful export");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_manifest_write_goes_through_a_symlink_and_keeps_existing_permissions() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let out = dir.path().join("out");
        fs::create_dir(&store).unwrap();
        fs::create_dir(&out).unwrap();
        let real = store.join("frames.json");
        fs::write(&real, b"{}").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        // out/frames.json -> out/hop.json -> ../store/frames.json (relative hops).
        symlink("hop.json", out.join("frames.json")).unwrap();
        symlink("../store/frames.json", out.join("hop.json")).unwrap();

        let link = out.join("frames.json");
        write_json_atomic(&link, "{\"a\":1}").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert!(fs::symlink_metadata(out.join("hop.json")).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&real).unwrap(), b"{\"a\":1}");
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);

        // A dangling link creates its target, as `fs::write` did.
        let dangling = out.join("dangling.json");
        symlink("../store/new.json", &dangling).unwrap();
        write_json_atomic(&dangling, "{}").unwrap();
        assert!(fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(store.join("new.json")).unwrap(), b"{}");

        // A link loop is an error, not a hang or a replaced link.
        let looped = out.join("loop.json");
        symlink("loop.json", &looped).unwrap();
        assert!(write_json_atomic(&looped, "{}").is_err());
        assert!(fs::symlink_metadata(&looped).unwrap().file_type().is_symlink());
    }

    #[test]
    fn unremovable_stale_entry_stays_retained_in_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let old_pdf = root.join(format!("{}.pdf", frame_stem(1, Some("B1"), None)));
        fs::write(&old_pdf, b"old").unwrap();
        let mut first = sample_outcome(root, true, None, "B1");
        publish(root, &mut first, false).unwrap();

        // Replace the previous file with a directory so `still_stale` cannot prove removal safe.
        fs::remove_file(&old_pdf).unwrap();
        fs::create_dir(&old_pdf).unwrap();

        let new_pdf = root.join(format!("{}.pdf", frame_stem(1, Some("B2"), None)));
        fs::write(&new_pdf, b"new").unwrap();
        let mut next = sample_outcome(root, true, None, "B2");
        publish(root, &mut next, false).unwrap();
        assert!(old_pdf.is_dir());
        let retained = next.previous_outputs.as_ref().unwrap().retained.clone();
        assert!(retained.contains(&old_pdf.to_string_lossy().into_owned()));
    }
}
