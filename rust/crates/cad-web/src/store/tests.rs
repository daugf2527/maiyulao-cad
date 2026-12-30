use super::*;
use std::fs::File;
use std::io::Cursor;
use std::process::Command;

fn open_sized(store: &DocStore, from: Option<&StoredDoc>, bytes: u64) -> Result<StoredDoc, WebError> {
    store.create_doc(
        "plan.dxf",
        DocPlan {
            planned_bytes: bytes,
            family: from.map(|d| Arc::clone(&d.family)),
            is_new: false,
        },
        |target| {
            let f = File::create(target).map_err(|e| WebError::internal(e.to_string()))?;
            f.set_len(bytes).map_err(|e| WebError::internal(e.to_string()))
        },
    )
}

#[test]
fn stops_at_budget_and_only_evicts_forgotten_families() {
    let root = tempfile::tempdir().unwrap();
    let max = 3000;
    let big = 1000;
    let store = DocStore::new(root.path().to_path_buf(), None, max, Duration::from_secs(3600));

    let first = open_sized(&store, None, big).unwrap();
    let edited = open_sized(&store, Some(&first), big).unwrap();
    let other = open_sized(&store, None, big).unwrap();
    assert_eq!(open_sized(&store, None, big).err().map(|e| e.code), Some("STORAGE_FULL".into()));

    store.remove_doc(&other.id);
    let again = open_sized(&store, None, big).unwrap();
    assert_eq!(open_sized(&store, None, big).err().map(|e| e.code), Some("STORAGE_FULL".into()));

    // Touching `edited` refreshes the shared family timestamp, keeping `first` alive too.
    store.set_family_age_ms_for_test(&first.id, 4_000_000);
    store.get_doc(&edited.id).unwrap();
    assert_eq!(open_sized(&store, None, big).err().map(|e| e.code), Some("STORAGE_FULL".into()));
    assert!(first.file.exists());

    // Once forgotten without touching, both versions in the family are evicted.
    store.set_family_age_ms_for_test(&first.id, 4_000_000);
    open_sized(&store, None, big).unwrap();
    assert!(!first.file.exists());
    assert!(!edited.file.exists());
    assert!(again.file.exists());
    assert_eq!(store.get_doc(&first.id).unwrap_err().code, "DOC_GONE");
    store.clean_up();
}

#[test]
fn temp_files_count_toward_budget_and_release_room_on_completion() {
    let root = tempfile::tempdir().unwrap();
    let store = DocStore::new(root.path().to_path_buf(), None, 3000, Duration::from_secs(3600));
    let doc = open_sized(&store, None, 1000).unwrap();

    store
        .with_temp(
            &doc,
            TempSpec {
                ext: ".svg",
                planned_bytes: 0,
            },
            |target| {
                let f = File::create(target).map_err(|e| WebError::internal(e.to_string()))?;
                f.set_len(1000).map_err(|e| WebError::internal(e.to_string()))
            },
            |_| {
                open_sized(&store, None, 1000)?;
                assert_eq!(open_sized(&store, None, 1000).err().map(|e| e.code), Some("STORAGE_FULL".into()));
                Ok(())
            },
        )
        .unwrap();

    // Temp room was returned so a new 1000-byte doc fits now.
    open_sized(&store, None, 1000).unwrap();
    store.clean_up();
}

#[test]
fn streaming_upload_rejects_oversize_and_cleans_up_dir() {
    let root = tempfile::tempdir().unwrap();
    let store = DocStore::new(root.path().to_path_buf(), None, 10_000, Duration::from_secs(3600));
    let payload = vec![b'x'; 200];
    let err = store
        .add_upload_streaming("big.dwg", 10, 100, Cursor::new(payload))
        .err()
        .unwrap();
    assert_eq!(err.code, "FILE_TOO_BIG");
    let ok = store
        .add_upload_streaming("ok.dwg", 10, 100, Cursor::new(vec![b'y'; 50]))
        .unwrap();
    assert_eq!(ok.bytes, 50);
    store.clean_up();
}

#[test]
fn samples_ignore_symlinks_and_reject_traversal() {
    let root = tempfile::tempdir().unwrap();
    let samples = tempfile::tempdir().unwrap();
    fs::write(samples.path().join("real.dwg"), b"DWG").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(samples.path().join("real.dwg"), samples.path().join("link.dwg")).unwrap();

    let store = DocStore::new(root.path().to_path_buf(), Some(samples.path().to_path_buf()), 10_000, Duration::from_secs(60));
    assert_eq!(store.list_samples(), vec!["real.dwg"]);
    assert_eq!(store.add_sample("../real.dwg").err().map(|e| e.code), Some("NOT_FOUND".into()));
    assert_eq!(store.add_sample("link.dwg").err().map(|e| e.code), Some("NOT_FOUND".into()));
    let loaded = store.add_sample("real.dwg").unwrap();
    assert_eq!(loaded.name, "real.dwg");
    store.clean_up();
}

#[test]
fn warm_lru_stops_keeping_older_than_four() {
    let root = tempfile::tempdir().unwrap();
    let store = DocStore::new(root.path().to_path_buf(), None, 100_000, Duration::from_secs(60));
    let mut docs = Vec::new();
    for _ in 0..6 {
        let d = open_sized(&store, None, 10).unwrap();
        d.jobs.remember("k", 1i32);
        docs.push(d);
    }
    assert_eq!(docs[0].jobs.cached_count(), 0);
    assert_eq!(docs[1].jobs.cached_count(), 0);
    for d in &docs[2..] {
        assert_eq!(d.jobs.cached_count(), 1);
    }
    store.clean_up();
}

#[test]
fn parses_work_dir_pid_prefix() {
    assert_eq!(work_dir::parse_work_dir_pid("maiyulao-web-12345-xyz"), Some(12345));
    assert_eq!(work_dir::parse_work_dir_pid("maiyulao-web-0-xyz"), None);
    assert_eq!(work_dir::parse_work_dir_pid("other-12345-xyz"), None);
}

#[cfg(unix)]
#[test]
fn removes_only_dead_pid_leftovers() {
    let parent = tempfile::tempdir().unwrap();
    let mut child = Command::new("true").spawn().unwrap();
    let dead_pid = child.id();
    child.wait().unwrap();

    let dead_dir = parent.path().join(format!("maiyulao-web-{dead_pid}-old"));
    let live_dir = parent.path().join(format!("maiyulao-web-{}-cur", std::process::id()));
    let other_dir = parent.path().join("other-dir");
    fs::create_dir_all(&dead_dir).unwrap();
    fs::create_dir_all(&live_dir).unwrap();
    fs::create_dir_all(&other_dir).unwrap();

    work_dir::remove_leftovers(parent.path());
    assert!(!dead_dir.exists());
    assert!(live_dir.exists());
    assert!(other_dir.exists());
}

#[test]
fn new_doc_flag_is_inherited_across_family_and_serialized_only_when_true() {
    let root = tempfile::tempdir().unwrap();
    let store = DocStore::new(root.path().to_path_buf(), None, 10_000, Duration::from_secs(60));
    let created = store
        .create_doc(
            "Drawing1.dwg",
            DocPlan {
                planned_bytes: 10,
                family: None,
                is_new: true,
            },
            |target| std::fs::write(target, b"0\nEOF\n").map_err(|e| WebError::internal(e.to_string())),
        )
        .unwrap();
    assert!(created.is_new);
    let created_json = serde_json::to_value(created.summary()).unwrap();
    assert_eq!(created_json["isNew"], true);

    let edited = store
        .create_doc(
            &created.name,
            DocPlan {
                planned_bytes: created.bytes,
                family: Some(Arc::clone(&created.family)),
                is_new: false,
            },
            |target| std::fs::write(target, b"0\nEOF\n").map_err(|e| WebError::internal(e.to_string())),
        )
        .unwrap();
    assert!(edited.is_new);
    assert_eq!(serde_json::to_value(edited.summary()).unwrap()["isNew"], true);

    let uploaded = open_sized(&store, None, 10).unwrap();
    assert!(!uploaded.is_new);
    let uploaded_json = serde_json::to_value(uploaded.summary()).unwrap();
    assert!(uploaded_json.get("isNew").is_none());
    store.clean_up();
}

#[test]
fn preload_file_references_source_in_place_and_never_deletes_it() {
    let root = tempfile::tempdir().unwrap();
    let src_dir = tempfile::tempdir().unwrap();
    let src_file = src_dir.path().join("plan.dwg");
    fs::write(&src_file, b"AC1032_PAYLOAD").unwrap();
    let store = DocStore::new(root.path().to_path_buf(), None, 10, Duration::from_secs(60));
    let summary = store.preload_file(&src_file).unwrap();
    let doc = store.get_doc(&summary.id).unwrap();
    assert_eq!(doc.file, fs::canonicalize(&src_file).unwrap());
    assert!(doc.dir.is_dir());
    assert!(fs::read_dir(&doc.dir).unwrap().next().is_none(), "preload must not copy source into work dir");
    store.remove_doc(&summary.id);
    assert!(src_file.is_file(), "removing preloaded doc must never delete source file");
    assert!(!doc.dir.exists());
    store.clean_up();
}
