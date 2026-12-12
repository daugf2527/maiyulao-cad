//! The destination is only replaced after a complete, verified PDF is on disk.
use crate::cache_version::check_cancelled;
use std::{fs, io::Write, path::Path};

pub(super) fn finish(
    doc: krilla::Document,
    source: &Path,
    target: &Path,
    page_count: usize,
    layers: &super::Layers,
    cad: &acadrust::CadDocument,
    degraded_reasons: &mut Vec<String>,
) -> Result<f64, String> {
    check_cancelled()?;
    let raw = doc
        .finish()
        .map_err(|e| format!("krilla PDF finalize failed: {e:?}"))?;
    check_cancelled()?;
    let _pdf_verify_budget = crate::memory_budget::reserve(
        "PDF finalize & verify",
        raw.len().saturating_mul(6),
    )?;
    let parsed = lopdf::Document::load_mem(&raw).map_err(|e| format!("Invalid PDF: {e}"))?;
    if page_count == 0 || parsed.get_pages().len() != page_count {
        return Err("PDF page count mismatch".to_owned());
    }
    let adapt = || -> Result<Vec<u8>, String> {
        let adapted = layers
            .adapt(parsed, cad)
            .map_err(|e| format!("PDF layers: {e}"))?;
        let _reverify_budget = crate::memory_budget::reserve(
            "PDF layered verify",
            adapted.len().saturating_mul(4),
        )?;
        let checked =
            lopdf::Document::load_mem(&adapted).map_err(|e| format!("Invalid layered PDF: {e}"))?;
        if checked.get_pages().len() != page_count {
            return Err("Layered PDF page count mismatch".to_owned());
        }
        drop(checked);
        Ok(adapted)
    };
    let bytes = if layers.enabled() {
        match adapt() {
            Ok(adapted) => adapted,
            Err(e) if layers.required() => return Err(e),
            Err(_) => {
                check_cancelled()?;
                degraded_reasons.push("pdf_layers_unavailable".to_owned());
                raw
            }
        }
    } else {
        degraded_reasons.push("pdf_layers_unavailable".to_owned());
        raw
    };
    publish(source, target, &bytes, check_cancelled)?;
    Ok((bytes.len() as f64 / 1024.0 * 100.0).round() / 100.0)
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
    path.persist(target)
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
