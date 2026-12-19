//! Shared file identity for the document, scene and XREF caches.
//! All filesystem operations run outside the global LRU locks.
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime};
#[cfg(unix)]
use std::time::UNIX_EPOCH;

use crate::error_classify::CadError;

/// Files up to 4 MiB are always content-hashed (<0.15 ms with XXH3), eliminating
/// any reliance on filesystem timestamp granularity for typical drawings.
const FAST_CONTENT_CHECK_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Guard window matching Git's "racily clean" index protection: standard Linux LTS
/// kernels (e.g. 5.15 / 6.8 without multigrain timestamps) update `mtime` and `ctime`
/// from `ktime_get_coarse_real_ts64()` (~1-10 ms ticks with non-zero `tv_nsec`), while
/// legacy/network filesystems may use 1-2 s ticks. A stamp is only considered settled
/// once wall-clock verification finishes strictly past `max(mtime, ctime) + 2.5 s`.
const RACY_TIMESTAMP_GUARD: Duration = Duration::from_millis(2500);

/// Sample slice size (head + middle + tail) checked even when a large file's stamp is settled.
const PROBE_SLICE_BYTES: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FileStamp {
    size: u64,
    modified: Option<SystemTime>,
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

    /// Latest metadata timestamp (`max(mtime, ctime)`) on Unix when both are valid.
    /// Returns `None` on non-Unix platforms (where `ctime` is unavailable), forcing content checks.
    fn latest_timestamp(self) -> Option<SystemTime> {
        #[cfg(unix)]
        {
            let mtime = self.modified?;
            let (csec, cnsec) = (self.identity.2, self.identity.3);
            if csec < 0 || !(0..1_000_000_000).contains(&cnsec) {
                return None;
            }
            let ctime = UNIX_EPOCH
                .checked_add(Duration::new(csec as u64, cnsec as u32))?;
            Some(if ctime > mtime { ctime } else { mtime })
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    fn is_settled_at(self, verified_at: SystemTime) -> bool {
        let Some(latest) = self.latest_timestamp() else {
            return false;
        };
        match verified_at.duration_since(latest) {
            Ok(elapsed) => elapsed >= RACY_TIMESTAMP_GUARD,
            Err(_) => false,
        }
    }
}

fn force_verify_content() -> bool {
    std::env::var_os("CADPEEK_VERIFY_CONTENT").is_some_and(|v| v == "1")
}

/// Whether every read hashes the full file content: on unix only with `CADPEEK_VERIFY_CONTENT=1`
/// (default off), elsewhere always. This only reports the setting: on unix a file of at most
/// 4 MiB, or whose stamp is not yet settled past the coarse-timestamp guard, is content-checked
/// regardless.
pub(crate) fn verify_content_enabled() -> bool {
    !cfg!(unix) || force_verify_content()
}

fn compute_probe_digest(file: &mut fs::File, size: u64) -> io::Result<u64> {
    if size == 0 {
        return Ok(0);
    }
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    let mut buf = [0u8; PROBE_SLICE_BYTES];
    let slice = (PROBE_SLICE_BYTES as u64).min(size);
    let offsets: [u64; 3] = [0, (size - slice) / 2, size - slice];
    let mut prev = u64::MAX;
    for off in offsets {
        if off == prev {
            continue;
        }
        prev = off;
        file.seek(SeekFrom::Start(off))?;
        let n = slice as usize;
        file.read_exact(&mut buf[..n])?;
        hasher.update(&off.to_le_bytes());
        hasher.update(&buf[..n]);
    }
    Ok(hasher.digest())
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FileVersion {
    stamp: FileStamp,
    digest: u128,
    probe_digest: u64,
    stamp_settled: bool,
}

impl PartialEq for FileVersion {
    fn eq(&self, other: &Self) -> bool {
        self.stamp == other.stamp && self.digest == other.digest
    }
}

impl Eq for FileVersion {}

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
    fn can_reuse_with_probe(self, current_stamp: FileStamp) -> bool {
        self.stamp_settled
            && current_stamp.size > FAST_CONTENT_CHECK_MAX_BYTES
            && current_stamp == self.stamp
            && !force_verify_content()
    }

    /// Reuse a previously verified digest only when the complete stamp is settled outside the
    /// filesystem coarse-timestamp race window AND a head/middle/tail probe still matches.
    /// Files `<= 4 MiB` (and any racily-recent files) always stream-hash the entire content.
    pub(crate) fn read(path: &Path, previous: Option<Self>) -> Result<Self, CadError> {
        for _ in 0..MAX_LOAD_ATTEMPTS {
            let stamp = FileStamp::read(path)
                .map_err(|e| CadError::file_not_found(format!("{} ({e})", path.display())))?;
            let mut file = fs::File::open(path).map_err(|e| CadError::from(e.to_string()))?;
            if let Some(old) = previous {
                if old.can_reuse_with_probe(stamp) {
                    if let Ok(probe) = compute_probe_digest(&mut file, stamp.size) {
                        if probe == old.probe_digest && FileStamp::read(path).ok() == Some(stamp) {
                            return Ok(old);
                        }
                    }
                    file.seek(SeekFrom::Start(0))
                        .map_err(|e| CadError::runtime(e.to_string()))?;
                }
            }
            let timer = crate::cad_trace::identity_timer();
            let mut hasher = xxhash_rust::xxh3::Xxh3::new();
            let mut buf = vec![0; 64 * 1024];
            let mut remaining = stamp.size;
            while remaining > 0 {
                check_cancelled_typed()?;
                let n = remaining.min(buf.len() as u64) as usize;
                match file.read_exact(&mut buf[..n]) {
                    Ok(()) => hasher.update(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                    Err(e) => return Err(CadError::runtime(e.to_string())),
                }
                remaining -= n as u64;
            }
            record_full_hash(stamp.size - remaining, timer);
            let probe_digest = if stamp.size > FAST_CONTENT_CHECK_MAX_BYTES {
                match compute_probe_digest(&mut file, stamp.size) {
                    Ok(p) => p,
                    Err(_) => continue,
                }
            } else {
                0
            };
            if remaining == 0 && FileStamp::read(path).ok() == Some(stamp) {
                let settled = stamp.is_settled_at(SystemTime::now());
                return Ok(Self {
                    stamp,
                    digest: hasher.digest128(),
                    probe_digest,
                    stamp_settled: settled,
                });
            }
        }
        Err(CadError::input_changed(
            "file changed while computing its version",
        ))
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
            probe_digest: 0,
            stamp_settled: false,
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

fn accept_expected(expected: &str, actual: String, legacy_v1: Option<&str>) -> Result<String, CadError> {
    if crate::doc_identity::doc_id_accepts(expected, &actual, legacy_v1) {
        return Ok(actual);
    }
    Err(CadError::input_changed(format!(
        "snapshot_version mismatch (expected {expected}, current {actual}); drawing or referenced XREF changed during pagination, restart from offset 0"
    )))
}

pub(crate) fn check_cancelled_typed() -> Result<(), CadError> {
    if crate::mcp_stdio::request_cancelled() {
        Err(CadError::cancelled("request cancelled"))
    } else {
        Ok(())
    }
}

pub(crate) fn check_cancelled() -> Result<(), String> {
    check_cancelled_typed().map_err(String::from)
}

pub(crate) fn wait_for_key(lock: &Mutex<()>) -> Result<std::sync::MutexGuard<'_, ()>, CadError> {
    if crate::mcp_stdio::current_request().is_none() {
        return Ok(lock.lock().unwrap_or_else(|e| e.into_inner()));
    }
    loop {
        check_cancelled_typed()?;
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

/// Apply standard umask-derived permissions (or preserve existing regular target permissions on
/// overwrite) without following symlinks at either `tmp_path` or `target`, before atomically
/// persisting a `tempfile::TempPath` (which `tempfile` creates as `0600` on Unix).
pub(crate) fn apply_publish_permissions_nofollow(tmp_path: &Path, target: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Never follow a symlink at tmp_path; only chmod regular staging files.
        let Ok(tmp_meta) = fs::symlink_metadata(tmp_path) else {
            return;
        };
        if !tmp_meta.file_type().is_file() {
            return;
        }
        // Inspect target with symlink_metadata (lstat) so symlinks are never followed and
        // symlink mode bits (0777) are never copied onto the published file.
        let mode = fs::symlink_metadata(target)
            .ok()
            .filter(|m| m.file_type().is_file())
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or_else(|| 0o666 & !process_umask_unix());
        let _ = fs::set_permissions(tmp_path, fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        let _ = (tmp_path, target);
    }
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
    apply_publish_permissions_nofollow(tmp.as_ref(), target);
    tmp.persist(target)
}

pub(crate) fn persist_noclobber_with_umask(
    tmp: tempfile::TempPath,
    target: &Path,
) -> Result<(), tempfile::PathPersistError> {
    apply_publish_permissions_nofollow(tmp.as_ref(), target);
    tmp.persist_noclobber(target)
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
    use std::io::Write;

    #[test]
    fn version_tracks_restored_mtime_and_touch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("part.dxf");
        fs::write(&path, b"012345").unwrap();
        let before = FileVersion::read(&path, None).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        let original = file.metadata().unwrap().modified().unwrap();
        file.set_modified(original + Duration::from_secs(1))
            .unwrap();
        let touched = FileVersion::read(&path, Some(before)).unwrap();
        assert!(before.same_content(touched));
        fs::write(&path, b"012346").unwrap();
        file.set_modified(original).unwrap();
        assert!(!before.unchanged(&path));
        fs::remove_file(&path).unwrap();
        assert!(!touched.unchanged(&path));
    }

    #[test]
    fn version_detects_same_tick_inplace_edit_even_on_large_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.dwg");
        let len = (FAST_CONTENT_CHECK_MAX_BYTES as usize) + 256 * 1024;
        let payload = vec![0x41u8; len];
        fs::write(&path, &payload).unwrap();

        let before = FileVersion::read(&path, None).unwrap();
        // Newly written file falls inside the racy coarse-timestamp guard window.
        assert!(!before.stamp_settled);

        let mut file = fs::File::options().write(true).open(&path).unwrap();
        let original = file.metadata().unwrap().modified().unwrap();
        // Mutate a single interior byte far away from head/middle/tail probe slices
        // and immediately restore the original mtime within the same millisecond tick.
        file.seek(SeekFrom::Start(1_234_567)).unwrap();
        file.write_all(b"Z").unwrap();
        file.flush().unwrap();
        file.set_modified(original).unwrap();

        assert!(!before.unchanged(&path));
    }

    #[test]
    fn coarse_timestamp_collision_rules_are_deterministic() {
        let now = SystemTime::now();
        let recent_mtime = now - Duration::from_millis(10);
        let settled_mtime = now - Duration::from_secs(60);

        #[cfg(unix)]
        let (recent_stamp, settled_stamp) = {
            let r_dur = recent_mtime.duration_since(UNIX_EPOCH).unwrap();
            let s_dur = settled_mtime.duration_since(UNIX_EPOCH).unwrap();
            (
                FileStamp {
                    size: FAST_CONTENT_CHECK_MAX_BYTES + 1024,
                    modified: Some(recent_mtime),
                    identity: (1, 99, r_dur.as_secs() as i64, 432_000_000),
                },
                FileStamp {
                    size: FAST_CONTENT_CHECK_MAX_BYTES + 1024,
                    modified: Some(settled_mtime),
                    identity: (1, 99, s_dur.as_secs() as i64, 432_000_000),
                },
            )
        };
        #[cfg(not(unix))]
        let (recent_stamp, settled_stamp) = (
            FileStamp {
                size: FAST_CONTENT_CHECK_MAX_BYTES + 1024,
                modified: Some(recent_mtime),
            },
            FileStamp {
                size: FAST_CONTENT_CHECK_MAX_BYTES + 1024,
                modified: Some(settled_mtime),
            },
        );

        assert!(!recent_stamp.is_settled_at(now));
        let unsettled = FileVersion {
            stamp: recent_stamp,
            digest: 111,
            probe_digest: 222,
            stamp_settled: recent_stamp.is_settled_at(now),
        };
        assert!(!unsettled.can_reuse_with_probe(recent_stamp));

        #[cfg(unix)]
        {
            assert!(settled_stamp.is_settled_at(now));
            let settled_large = FileVersion {
                stamp: settled_stamp,
                digest: 111,
                probe_digest: 222,
                stamp_settled: true,
            };
            assert!(settled_large.can_reuse_with_probe(settled_stamp));

            // Small/medium files (<= 4 MiB) always re-verify content even when settled.
            let mut settled_small_stamp = settled_stamp;
            settled_small_stamp.size = FAST_CONTENT_CHECK_MAX_BYTES;
            let settled_small = FileVersion {
                stamp: settled_small_stamp,
                digest: 111,
                probe_digest: 0,
                stamp_settled: true,
            };
            assert!(!settled_small.can_reuse_with_probe(settled_small_stamp));
        }
    }
}
