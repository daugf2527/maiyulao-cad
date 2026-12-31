//! Document workspace store, 4 GiB disk budget, 12h expiry eviction, 4-doc warm LRU,
//! streaming upload writer, and safe sample/temp-file lifecycle.

pub mod files;
pub mod work_dir;

#[cfg(test)]
mod tests;

pub use files::{check_file_name, drawing_extension};

use crate::backend::WebError;
use crate::jobs::JobCoordinator;
use files::{
    file_too_big_error, generate_uuid_v4, list_samples_in, remove_path_any, size_of_path,
    stream_to_file,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const MAX_STORED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const FORGOTTEN_DURATION: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_WARM_DOCS: usize = 4;

fn is_false(value: &bool) -> bool {
    !*value
}

/// Public document descriptor returned across `/api/docs`, `/api/samples`, and `/api/session`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocSummary {
    pub id: String,
    pub name: String,
    pub bytes: u64,
    #[serde(default, rename = "isNew", skip_serializing_if = "is_false")]
    pub is_new: bool,
}

#[derive(Debug)]
pub struct DocFamily {
    last_used_ms: AtomicI64,
    is_new: bool,
}

impl DocFamily {
    fn touch(&self, now_ms: i64) {
        self.last_used_ms.store(now_ms, Ordering::Release);
    }

    fn last_used_ms(&self) -> i64 {
        self.last_used_ms.load(Ordering::Acquire)
    }

    pub fn is_new(&self) -> bool {
        self.is_new
    }
}

/// Live handle to an open drawing version stored under the server work directory.
#[derive(Clone)]
pub struct StoredDoc {
    pub id: String,
    pub name: String,
    pub bytes: u64,
    pub is_new: bool,
    pub file: PathBuf,
    pub dir: PathBuf,
    pub jobs: JobCoordinator,
    pub family: Arc<DocFamily>,
    room_id: u64,
}

impl std::fmt::Debug for StoredDoc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredDoc")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("bytes", &self.bytes)
            .field("is_new", &self.is_new)
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

impl StoredDoc {
    pub fn summary(&self) -> DocSummary {
        DocSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            bytes: self.bytes,
            is_new: self.is_new,
        }
    }
}

/// Disk-budget descriptor for a temporary scratch file or directory.
#[derive(Debug, Clone, Copy)]
pub struct TempSpec<'a> {
    pub ext: &'a str,
    pub planned_bytes: u64,
}

/// Disk-budget plan when registering a new drawing version.
#[derive(Clone, Default)]
pub struct DocPlan {
    pub planned_bytes: u64,
    pub family: Option<Arc<DocFamily>>,
    pub is_new: bool,
}

struct StoreInner {
    work_dir: Option<PathBuf>,
    next_room_id: u64,
    rooms: HashMap<u64, u64>,
    docs: HashMap<String, StoredDoc>,
    lru_order: Vec<String>,
    preloaded_id: Option<String>,
}

/// Thread-safe manager for open documents, temp scratch files, and disk quotas.
pub struct DocStore {
    work_root: PathBuf,
    samples_dir: Option<PathBuf>,
    max_stored_bytes: u64,
    forgotten_ms: i64,
    epoch: Instant,
    state: Mutex<StoreInner>,
}

impl DocStore {
    pub fn new(
        work_root: PathBuf,
        samples_dir: Option<PathBuf>,
        max_stored_bytes: u64,
        forgotten_after: Duration,
    ) -> Self {
        Self {
            work_root,
            samples_dir,
            max_stored_bytes,
            forgotten_ms: i64::try_from(forgotten_after.as_millis()).unwrap_or(i64::MAX),
            epoch: Instant::now(),
            state: Mutex::new(StoreInner {
                work_dir: None,
                next_room_id: 1,
                rooms: HashMap::new(),
                docs: HashMap::new(),
                lru_order: Vec::new(),
                preloaded_id: None,
            }),
        }
    }

    pub fn preloaded_doc(&self) -> Option<DocSummary> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = guard.preloaded_id.as_ref()?;
        guard.docs.get(id).map(StoredDoc::summary)
    }

    pub fn preload_file(&self, source: &Path) -> Result<DocSummary, WebError> {
        let meta = fs::symlink_metadata(source)
            .map_err(|err| WebError::unprocessable("FILE_NOT_FOUND", format!("Cannot open file: {err}")))?;
        if !meta.file_type().is_file() {
            return Err(WebError::unprocessable("FILE_NOT_FOUND", "Preloaded path is not a regular file."));
        }
        let name = source
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| WebError::unprocessable("BAD_NAME", "Invalid file name."))?;
        let _ext = check_file_name(name)?;
        let canonical = fs::canonicalize(source)
            .map_err(|err| WebError::unprocessable("FILE_NOT_FOUND", format!("Cannot open file: {err}")))?;
        let id = generate_uuid_v4()?;
        let base_dir = self.ensure_work_dir()?;
        let dir = base_dir.join(&id);
        fs::create_dir_all(&dir)
            .map_err(|err| WebError::internal(format!("Failed creating doc directory: {err}")))?;
        let now_ms = self.now_ms();
        let doc = StoredDoc {
            id: id.clone(),
            name: name.to_string(),
            bytes: meta.len(),
            is_new: false,
            file: canonical,
            dir,
            jobs: JobCoordinator::new(),
            family: Arc::new(DocFamily {
                last_used_ms: AtomicI64::new(now_ms),
                is_new: false,
            }),
            // Zero copied bytes in the temporary workspace; `remove_doc` only removes `dir`.
            room_id: 0,
        };
        let summary = doc.summary();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.docs.insert(id.clone(), doc);
        guard.lru_order.push(id.clone());
        guard.preloaded_id = Some(id);
        enforce_warm_limit(&mut guard);
        Ok(summary)
    }

    pub fn create_doc<F>(&self, name: &str, plan: DocPlan, write_fn: F) -> Result<StoredDoc, WebError>
    where
        F: FnOnce(&Path) -> Result<(), WebError>,
    {
        let ext = check_file_name(name)?;
        let id = generate_uuid_v4()?;
        let base_dir = self.ensure_work_dir()?;
        let dir = base_dir.join(&id);
        let file = dir.join(format!("drawing{ext}"));

        let (room_id, actual_bytes) = self.write_in_room(&file, plan.planned_bytes, |target| {
            fs::create_dir_all(&dir)
                .map_err(|err| WebError::internal(format!("Failed creating doc directory: {err}")))?;
            write_fn(target)
        });
        let actual_bytes = match actual_bytes {
            Ok(bytes) => bytes,
            Err(err) => {
                if let Err(_rm_err) = fs::remove_dir_all(&dir) {}
                return Err(err);
            }
        };

        let now_ms = self.now_ms();
        let (family, is_new) = match plan.family {
            Some(existing) => {
                let inherited = existing.is_new;
                (existing, inherited)
            }
            None => (
                Arc::new(DocFamily {
                    last_used_ms: AtomicI64::new(now_ms),
                    is_new: plan.is_new,
                }),
                plan.is_new,
            ),
        };
        let base_name = Path::new(name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(name)
            .to_string();
        let doc = StoredDoc {
            id: id.clone(),
            name: base_name,
            bytes: actual_bytes,
            is_new,
            file,
            dir,
            jobs: JobCoordinator::new(),
            family,
            room_id,
        };
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.docs.insert(id.clone(), doc.clone());
        guard.lru_order.push(id);
        enforce_warm_limit(&mut guard);
        Ok(doc)
    }

    /// Stream an upload straight onto disk while counting bytes up to `max_upload_bytes`.
    pub fn add_upload_streaming<R: Read>(
        &self,
        name: &str,
        planned_bytes: u64,
        max_upload_bytes: u64,
        reader: R,
    ) -> Result<StoredDoc, WebError> {
        check_file_name(name)?;
        if planned_bytes > max_upload_bytes {
            return Err(file_too_big_error());
        }
        self.create_doc(
            name,
            DocPlan {
                planned_bytes,
                family: None,
                is_new: false,
            },
            |target| stream_to_file(target, max_upload_bytes, reader),
        )
    }

    /// Run `read_fn` against a temporary scratch file/folder tracked inside the 4 GiB disk budget.
    pub fn with_temp<T, W, R>(
        &self,
        doc: &StoredDoc,
        spec: TempSpec<'_>,
        write_fn: W,
        read_fn: R,
    ) -> Result<T, WebError>
    where
        W: FnOnce(&Path) -> Result<(), WebError>,
        R: FnOnce(&Path) -> Result<T, WebError>,
    {
        let temp_id = generate_uuid_v4()?;
        let target = doc.dir.join(format!("{temp_id}{}", spec.ext));
        let (room_id, res) = self.write_in_room(&target, spec.planned_bytes, write_fn);
        let outcome = match res {
            Ok(_) => read_fn(&target),
            Err(err) => Err(err),
        };
        if let Err(_err) = remove_path_any(&target) {}
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.rooms.remove(&room_id);
        outcome
    }

    pub fn list_samples(&self) -> Vec<String> {
        let Some(dir) = self.samples_dir.as_deref() else {
            return Vec::new();
        };
        list_samples_in(dir)
    }

    pub fn add_sample(&self, name: &str) -> Result<StoredDoc, WebError> {
        if name.is_empty()
            || name.contains('/')
            || name.contains('\\')
            || !self.list_samples().iter().any(|s| s == name)
        {
            return Err(WebError::unprocessable("NOT_FOUND", "That sample does not exist."));
        }
        let dir = self
            .samples_dir
            .as_deref()
            .ok_or_else(|| WebError::unprocessable("NOT_FOUND", "That sample does not exist."))?;
        let sample = dir.join(name);
        let meta = fs::symlink_metadata(&sample)
            .map_err(|_| WebError::unprocessable("NOT_FOUND", "That sample does not exist."))?;
        if !meta.file_type().is_file() {
            return Err(WebError::unprocessable("NOT_FOUND", "That sample does not exist."));
        }
        self.create_doc(
            name,
            DocPlan {
                planned_bytes: meta.len(),
                family: None,
                is_new: false,
            },
            |target| {
                fs::copy(&sample, target)
                    .map(|_| ())
                    .map_err(|err| WebError::internal(format!("Failed copying sample: {err}")))
            },
        )
    }

    pub fn get_doc(&self, id: &str) -> Result<StoredDoc, WebError> {
        let now_ms = self.now_ms();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let doc = guard.docs.get(id).cloned().ok_or_else(|| {
            WebError::unprocessable("DOC_GONE", "This drawing is no longer open. Please open it again.")
        })?;
        doc.family.touch(now_ms);
        guard.lru_order.retain(|existing| existing != id);
        guard.lru_order.push(id.to_string());
        doc.jobs.set_keeping(true);
        enforce_warm_limit(&mut guard);
        Ok(doc)
    }

    pub fn remove_doc(&self, id: &str) {
        let removed = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.preloaded_id.as_deref() == Some(id) {
                guard.preloaded_id = None;
            }
            guard.lru_order.retain(|existing| existing != id);
            if let Some(doc) = guard.docs.remove(id) {
                guard.rooms.remove(&doc.room_id);
                Some(doc)
            } else {
                None
            }
        };
        if let Some(doc) = removed {
            doc.jobs.clear_jobs();
            if let Err(_err) = fs::remove_dir_all(&doc.dir) {}
        }
    }

    pub fn clean_up(&self) {
        let (jobs_to_clear, work_dir) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let jobs: Vec<JobCoordinator> = guard.docs.values().map(|d| d.jobs.clone()).collect();
            guard.docs.clear();
            guard.rooms.clear();
            guard.lru_order.clear();
            guard.preloaded_id = None;
            (jobs, guard.work_dir.take())
        };
        for job in jobs_to_clear {
            job.clear_jobs();
        }
        if let Some(dir) = work_dir {
            for attempt in 0..10 {
                if fs::remove_dir_all(&dir).is_ok() {
                    break;
                }
                if attempt < 9 {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    fn now_ms(&self) -> i64 {
        i64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(i64::MAX)
    }

    fn ensure_work_dir(&self) -> Result<PathBuf, WebError> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = &guard.work_dir {
            return Ok(dir.clone());
        }
        let dir = work_dir::open_work_dir(&self.work_root)?;
        guard.work_dir = Some(dir.clone());
        Ok(dir)
    }

    fn write_in_room<F>(
        &self,
        target: &Path,
        planned_bytes: u64,
        write_fn: F,
    ) -> (u64, Result<u64, WebError>)
    where
        F: FnOnce(&Path) -> Result<(), WebError>,
    {
        let room_id = match self.reserve_room(None, planned_bytes) {
            Ok(id) => id,
            Err(err) => return (0, Err(err)),
        };
        if let Err(err) = write_fn(target) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.rooms.remove(&room_id);
            return (room_id, Err(err));
        }
        let actual = match size_of_path(target) {
            Ok(sz) => sz,
            Err(err) => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.rooms.remove(&room_id);
                return (room_id, Err(err));
            }
        };
        if let Err(err) = self.reserve_room(Some(room_id), actual) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.rooms.remove(&room_id);
            return (room_id, Err(err));
        }
        (room_id, Ok(actual))
    }

    fn reserve_room(&self, existing_id: Option<u64>, bytes: u64) -> Result<u64, WebError> {
        let cutoff_ms = self.now_ms().saturating_sub(self.forgotten_ms);
        let (room_id, stale_docs) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut stale = Vec::new();
            if exceeds_budget(&guard.rooms, existing_id, bytes, self.max_stored_bytes) {
                let expired_ids: Vec<String> = guard
                    .docs
                    .iter()
                    .filter(|(_, d)| d.family.last_used_ms() < cutoff_ms)
                    .map(|(id, _)| id.clone())
                    .collect();
                let expired_set: HashSet<String> = expired_ids.iter().cloned().collect();
                if !expired_set.is_empty() {
                    guard.lru_order.retain(|id| !expired_set.contains(id));
                }
                for id in expired_ids {
                    if guard.preloaded_id.as_deref() == Some(id.as_str()) {
                        guard.preloaded_id = None;
                    }
                    if let Some(doc) = guard.docs.remove(&id) {
                        guard.rooms.remove(&doc.room_id);
                        stale.push(doc);
                    }
                }
            }
            if exceeds_budget(&guard.rooms, existing_id, bytes, self.max_stored_bytes) {
                drop(guard);
                purge_stale_docs(stale);
                return Err(WebError::unprocessable(
                    "STORAGE_FULL",
                    "There is no room for more copies of drawings.",
                ));
            }
            let id = match existing_id {
                Some(id) => id,
                None => {
                    let next = guard.next_room_id;
                    guard.next_room_id += 1;
                    next
                }
            };
            guard.rooms.insert(id, bytes);
            (id, stale)
        };
        purge_stale_docs(stale_docs);
        Ok(room_id)
    }

    #[cfg(test)]
    pub(crate) fn set_family_age_ms_for_test(&self, doc_id: &str, age_ms: i64) {
        let now = self.now_ms();
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(doc) = guard.docs.get(doc_id) {
            doc.family.touch(now - age_ms);
        }
    }
}

fn exceeds_budget(
    rooms: &HashMap<u64, u64>,
    existing_id: Option<u64>,
    new_bytes: u64,
    max_bytes: u64,
) -> bool {
    let others: u64 = rooms
        .iter()
        .filter(|(&id, _)| Some(id) != existing_id)
        .map(|(_, &sz)| sz)
        .fold(0u64, u64::saturating_add);
    others.saturating_add(new_bytes) > max_bytes
}

fn enforce_warm_limit(guard: &mut StoreInner) {
    let excess = guard.lru_order.len().saturating_sub(MAX_WARM_DOCS);
    for id in &guard.lru_order[..excess] {
        if let Some(doc) = guard.docs.get(id) {
            doc.jobs.stop_keeping();
        }
    }
}

fn purge_stale_docs(stale: Vec<StoredDoc>) {
    for doc in stale {
        doc.jobs.clear_jobs();
        if let Err(_err) = fs::remove_dir_all(&doc.dir) {}
    }
}
