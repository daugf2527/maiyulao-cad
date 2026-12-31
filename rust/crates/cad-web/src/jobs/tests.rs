use super::*;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

#[test]
fn shares_single_execution_and_caches_result() {
    let jobs = JobCoordinator::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));

    let j1 = jobs.clone();
    let r1 = Arc::clone(&runs);
    let g1 = Arc::clone(&gate);
    let h1 = std::thread::spawn(move || {
        j1.share("a", &CancelToken::new(), move || {
            r1.fetch_add(1, Ordering::SeqCst);
            let (mtx, cv) = &*g1;
            let mut open = mtx.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            Ok("done".to_string())
        })
    });

    std::thread::sleep(Duration::from_millis(20));
    let j2 = jobs.clone();
    let r2 = Arc::clone(&runs);
    let h2 = std::thread::spawn(move || {
        j2.share("a", &CancelToken::new(), move || {
            r2.fetch_add(1, Ordering::SeqCst);
            Ok("second".to_string())
        })
    });

    std::thread::sleep(Duration::from_millis(20));
    {
        let (mtx, cv) = &*gate;
        *mtx.lock().unwrap() = true;
        cv.notify_all();
    }
    assert_eq!(h1.join().unwrap().unwrap(), "done");
    assert_eq!(h2.join().unwrap().unwrap(), "done");
    assert_eq!(
        jobs.share("a", &CancelToken::new(), || Ok("again".to_string())).unwrap(),
        "done"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn cancels_only_after_last_waiter_leaves() {
    let jobs = JobCoordinator::new();
    let saw_cancel = Arc::new(AtomicBool::new(false));
    let t1 = CancelToken::new();
    let t2 = CancelToken::new();

    let j1 = jobs.clone();
    let t1_c = t1.clone();
    let sc1 = Arc::clone(&saw_cancel);
    let h1 = std::thread::spawn(move || {
        j1.share("a", &t1_c, move || -> Result<i32, CadError> {
            while !cad_kernel::request_ctx::request_cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
            sc1.store(true, Ordering::SeqCst);
            Err(CadError::cancelled("stopped"))
        })
    });

    std::thread::sleep(Duration::from_millis(20));
    let j2 = jobs.clone();
    let t2_c = t2.clone();
    let h2 = std::thread::spawn(move || j2.share("a", &t2_c, || Ok(99i32)));

    std::thread::sleep(Duration::from_millis(20));
    t1.cancel();
    std::thread::sleep(Duration::from_millis(20));
    assert!(!saw_cancel.load(Ordering::SeqCst));

    t2.cancel();
    assert_eq!(h2.join().unwrap().unwrap_err().code, "CANCELLED");
    assert_eq!(h1.join().unwrap().unwrap_err().code, "CANCELLED");
    assert!(saw_cancel.load(Ordering::SeqCst));
    assert_eq!(jobs.cached_count(), 0);
}

#[test]
fn failed_jobs_are_not_cached_and_stop_keeping_drops_cache() {
    let jobs = JobCoordinator::new();
    let err = jobs
        .share("bad", &CancelToken::new(), || -> Result<i32, CadError> {
            Err(CadError::invalid_args("nope"))
        })
        .unwrap_err();
    assert_eq!(err.code, "INVALID_ARGS");
    assert_eq!(jobs.cached_count(), 0);

    jobs.remember("old", 1i32);
    assert_eq!(jobs.cached_count(), 1);
    jobs.stop_keeping();
    assert_eq!(jobs.cached_count(), 0);
    jobs.remember("new", 2i32);
    assert_eq!(jobs.cached_count(), 0);
}

#[test]
fn share_inflight_coalesces_waiters_and_drops_finished_entry() {
    let jobs = JobCoordinator::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));

    let (j1, r1, g1) = (jobs.clone(), Arc::clone(&runs), Arc::clone(&gate));
    let h1 = std::thread::spawn(move || {
        j1.share_inflight("bin", &CancelToken::new(), move || {
            r1.fetch_add(1, Ordering::SeqCst);
            let (mtx, cv) = &*g1;
            let mut open = mtx.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            Ok(crate::SharedBytes::from(vec![7u8, 8, 9]))
        })
    });

    std::thread::sleep(Duration::from_millis(20));
    let (j2, r2) = (jobs.clone(), Arc::clone(&runs));
    let h2 = std::thread::spawn(move || {
        j2.share_inflight("bin", &CancelToken::new(), move || {
            r2.fetch_add(1, Ordering::SeqCst);
            Ok(crate::SharedBytes::from(vec![1u8]))
        })
    });

    std::thread::sleep(Duration::from_millis(20));
    {
        let (mtx, cv) = &*gate;
        *mtx.lock().unwrap() = true;
        cv.notify_all();
    }
    let a = h1.join().unwrap().unwrap();
    let b = h2.join().unwrap().unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(jobs.cached_count(), 0, "share_inflight must not retain finished payload");
}
