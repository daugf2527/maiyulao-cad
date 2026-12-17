//! Shared file identity for the document, scene and XREF caches.
//! All filesystem operations run outside the global LRU locks.
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FileStamp {
    size: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl FileStamp {
    fn read(path: &Path) -> io::Result<Self> {
        crate::cad_trace::count_identity(crate::cad_trace::IdentityCounter::Stats, 1);
        let m = fs::metadata(path)?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            size: m.len(),
            modified: m.modified().ok(),
            #[cfg(unix)]
            identity: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        })
    }

    fn needs_content_check(self) -> bool {
        #[cfg(unix)]
        if self.modified.is_some() && self.identity.3 != 0 {
            return verify_content_enabled();
        }
        true
    }
}

/// Whether every read hashes the full file content: on unix only with `CADPEEK_VERIFY_CONTENT=1`
/// (default off), elsewhere always. This only reports the setting: on unix a file without an
/// mtime, or whose ctime nanoseconds are 0, is content-checked regardless.
pub(crate) fn verify_content_enabled() -> bool {
    !cfg!(unix) || std::env::var_os("CADPEEK_VERIFY_CONTENT").is_some_and(|v| v == "1")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileVersion {
    stamp: FileStamp,
    digest: u128,
}

pub(crate) const MAX_LOAD_ATTEMPTS: usize = 3;

const CACHE_SLOTS: usize = 8;

pub(crate) trait CacheEntry {
    fn conflicts(&self, other: &Self) -> bool;
    fn estimated_bytes(&self) -> usize;
}

/// Oldest first. Both caches invalidate in-flight builders on clear and
/// return all discarded objects to the caller for destruction outside the lock.
pub(crate) struct BudgetCache<T> {
    pub(crate) entries: Vec<T>,
    pub(crate) generation: u64,
}

impl<T: CacheEntry> BudgetCache<T> {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::with_capacity(CACHE_SLOTS),
            generation: 0,
        }
    }

    pub(crate) fn clear(&mut self) -> Vec<T> {
        self.generation = self.generation.wrapping_add(1);
        std::mem::take(&mut self.entries)
    }

    pub(crate) fn total_bytes(&self) -> usize {
        self.entries.iter().fold(0usize, |sum, e| sum.saturating_add(e.estimated_bytes()))
    }

    pub(crate) fn promote(&mut self, matches: impl FnMut(&T) -> bool) -> Option<&mut T> {
        let index = self.entries.iter().position(matches)?;
        self.entries[index..].rotate_left(1);
        self.entries.last_mut()
    }

    pub(crate) fn insert_with_budget(&mut self, entry: T, budget: usize) -> Vec<T> {
        let mut evicted = Vec::new();
        // A retargeted symlink can conflict with two different cached paths.
        evicted.extend(self.entries.extract_if(.., |old| old.conflicts(&entry)));
        let bytes = entry.estimated_bytes();
        if budget == 0 {
            evicted.append(&mut self.entries);
        }
        if budget == 0 || bytes > budget {
            evicted.push(entry);
            return evicted;
        }
        while self.entries.len() >= CACHE_SLOTS || self.total_bytes() > budget - bytes {
            evicted.push(self.entries.remove(0));
        }
        self.entries.push(entry);
        evicted
    }
}

impl FileVersion {
    /// Reuse a previously verified digest only when the complete stamp still matches.
    /// Full checks stream the entire file even for inputs larger than 64 MiB.
    pub(crate) fn read(path: &Path, previous: Option<Self>) -> Result<Self, String> {
        for _ in 0..MAX_LOAD_ATTEMPTS {
            let stamp = FileStamp::read(path)
                .map_err(|e| format!("FileNotFound: {} ({e})", path.display()))?;
            if let Some(old) = previous {
                if stamp == old.stamp && !stamp.needs_content_check() {
                    return Ok(old);
                }
            }
            let timer = crate::cad_trace::identity_timer();
            let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
            let mut hasher = xxhash_rust::xxh3::Xxh3::new();
            let mut buf = vec![0; 64 * 1024];
            let mut remaining = stamp.size;
            while remaining > 0 {
                check_cancelled()?;
                let n = remaining.min(buf.len() as u64) as usize;
                match file.read_exact(&mut buf[..n]) {
                    Ok(()) => hasher.update(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                    Err(e) => return Err(e.to_string()),
                }
                remaining -= n as u64;
            }
            record_full_hash(stamp.size - remaining, timer);
            if remaining == 0 && FileStamp::read(path).ok() == Some(stamp) {
                return Ok(Self {
                    stamp,
                    digest: hasher.digest128(),
                });
            }
        }
        Err("InputChanged: file changed while computing its version".to_owned())
    }

    pub(crate) fn same_content(self, other: Self) -> bool {
        self.stamp.size == other.stamp.size && self.digest == other.digest
    }

    pub(crate) fn unchanged(self, path: &Path) -> bool {
        Self::read(path, Some(self)).is_ok_and(|v| self.same_content(v))
    }

    pub(crate) fn token(self) -> String {
        format!("{:032x}-{}", self.digest, self.stamp.size)
    }

    #[cfg(test)]
    pub(crate) fn sample(digest: u128) -> Self {
        Self {
            stamp: FileStamp::default(),
            digest,
        }
    }
}

/// Count one completed full-content hash in the active identity trace scope.
fn record_full_hash(bytes: u64, timer: Option<std::time::Instant>) {
    use crate::cad_trace::{count_identity, IdentityCounter};
    if timer.is_none() {
        return;
    }
    let kind = if crate::cad_trace::in_child_read() {
        IdentityCounter::ChildHashes
    } else {
        IdentityCounter::HostHashes
    };
    count_identity(kind, 1);
    count_identity(IdentityCounter::HashedBytes, bytes);
    crate::cad_trace::add_identity_elapsed(timer);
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
    let Some(exp) = expected.map(str::trim).filter(|s| !s.is_empty()) else {
        return crate::scene_ir::drawing_snapshot_version(path);
    };
    let (actual, legacy) = crate::scene_ir::drawing_identity(path)?;
    accept_expected(exp, actual, legacy.as_deref())
}

/// Same contract as [`verify_file_snapshot_version`], answered from the identity already
/// recorded for this path string in the current request when there is one.
pub fn verify_request_snapshot_version(
    path: &Path,
    expected: Option<&str>,
) -> Result<String, String> {
    let Some((actual, legacy)) = crate::doc_loader::request_identity(&path.to_string_lossy()) else {
        return verify_file_snapshot_version(path, expected);
    };
    match expected.map(str::trim).filter(|s| !s.is_empty()) {
        Some(exp) => accept_expected(exp, actual, legacy.as_deref()),
        None => Ok(actual),
    }
}

/// The current request's `doc_id` for `path`, derived when none is recorded yet; `None`
/// when no identity can be derived.
pub fn request_doc_id_or_derive(path: &str) -> Option<String> {
    verify_request_snapshot_version(Path::new(path), None).ok()
}

fn accept_expected(expected: &str, actual: String, legacy_v1: Option<&str>) -> Result<String, String> {
    if crate::doc_identity::doc_id_accepts(expected, &actual, legacy_v1) {
        return Ok(actual);
    }
    Err(format!(
        "InputChanged: snapshot_version mismatch (expected {expected}, current {actual}); drawing or referenced XREF changed during pagination, restart from offset 0"
    ))
}

pub(crate) fn check_cancelled() -> Result<(), String> {
    if crate::mcp_stdio::request_cancelled() {
        Err("Cancelled: request cancelled".to_owned())
    } else {
        Ok(())
    }
}

pub(crate) fn wait_for_key(lock: &Mutex<()>) -> Result<std::sync::MutexGuard<'_, ()>, String> {
    if crate::mcp_stdio::current_request().is_none() {
        return Ok(lock.lock().unwrap_or_else(|e| e.into_inner()));
    }
    loop {
        check_cancelled()?;
        match lock.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct KeyLocks(OnceLock<Mutex<HashMap<String, Weak<Mutex<()>>>>>);

impl KeyLocks {
    pub(crate) const fn new() -> Self {
        Self(OnceLock::new())
    }

    pub(crate) fn acquire(&self, key: &str) -> Arc<Mutex<()>> {
        let map = self.0.get_or_init(Mutex::default);
        let mut locks = map.lock().unwrap_or_else(|e| e.into_inner());
        if locks.len() > 64 {
            locks.retain(|_, w| w.strong_count() > 0);
        }
        if let Some(lock) = locks.get(key).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(key.to_owned(), Arc::downgrade(&lock));
        lock
    }
}

/// Apply standard umask-derived permissions (or preserve existing target permissions on overwrite)
/// before atomically persisting a `tempfile::TempPath` (which `tempfile` creates as `0600` on Unix).
#[cfg(unix)]
fn apply_publish_permissions(tmp_path: &Path, target: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(target)
        .ok()
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or_else(|| 0o666 & !process_umask_unix());
    let _ = fs::set_permissions(tmp_path, fs::Permissions::from_mode(mode));
}

#[cfg(unix)]
fn process_umask_unix() -> u32 {
    #[cfg(target_os = "linux")]
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Umask:") {
                if let Ok(mask) = u32::from_str_radix(rest.trim(), 8) {
                    return mask & 0o777;
                }
            }
        }
    }
    0o022
}

pub(crate) fn persist_temp_path_with_umask(
    tmp: tempfile::TempPath,
    target: &Path,
) -> Result<(), tempfile::PathPersistError> {
    #[cfg(unix)]
    apply_publish_permissions(tmp.as_ref(), target);
    tmp.persist(target)
}

pub(crate) fn persist_named_temp_with_umask(
    tmp: tempfile::NamedTempFile,
    target: &Path,
) -> Result<(), tempfile::PathPersistError> {
    persist_temp_path_with_umask(tmp.into_temp_path(), target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_tracks_restored_mtime_and_touch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("part.dxf");
        fs::write(&path, b"012345").unwrap();
        let before = FileVersion::read(&path, None).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        let original = file.metadata().unwrap().modified().unwrap();
        file.set_modified(original + std::time::Duration::from_secs(1))
            .unwrap();
        let touched = FileVersion::read(&path, Some(before)).unwrap();
        assert!(before.same_content(touched));
        fs::write(&path, b"012346").unwrap();
        file.set_modified(original).unwrap();
        assert!(!before.unchanged(&path));
        fs::remove_file(&path).unwrap();
        assert!(!touched.unchanged(&path));
    }
}
