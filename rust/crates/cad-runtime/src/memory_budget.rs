//! Non-blocking admission estimates for both transient work (`Reservation`) and
//! reference-counted shared objects (`Lease`, released only when the last `Arc` drops).
//! Third-party allocations still need OS isolation for a hard bound.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Mutex, OnceLock};

use crate::error_classify::CadError;

const MIB: usize = 1 << 20;
static TOTAL_RESERVED: AtomicUsize = AtomicUsize::new(0);
static SHARED_LIVE: AtomicUsize = AtomicUsize::new(0);
static EVICTING_CACHES: AtomicBool = AtomicBool::new(false);
static CACHE_EVICTION_HOOKS: OnceLock<Mutex<Vec<fn()>>> = OnceLock::new();

/// Register a process-global idle-cache eviction callback invoked when working-set budget is
/// exceeded. Idempotent: duplicate function pointers are ignored.
pub fn register_cache_eviction_hook(hook: fn()) {
    let hooks = CACHE_EVICTION_HOOKS.get_or_init(|| Mutex::new(Vec::new()));
    let mut guard = hooks.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.iter().any(|&existing| std::ptr::fn_addr_eq(existing, hook)) {
        guard.push(hook);
    }
}

/// Register the font/typeface/SHX cache eviction hook (breaks Back-Edge C: `memory_budget -> render`).
pub fn register_font_cache_clear_hook(hook: fn()) {
    register_cache_eviction_hook(hook);
}

/// Return the configured process working-set admission ceiling in bytes (`RuntimeConfig`).
pub fn working_set_budget_bytes() -> usize {
    crate::runtime_config::RuntimeConfig::from_env().working_set_bytes()
}

#[doc(hidden)]
pub fn with_test_limit<T>(limit: usize, f: impl FnOnce() -> T) -> T {
    cad_kernel::request_ctx::with_memory_limit_override(limit, f)
}

#[derive(Debug)]
#[must_use]
pub struct Reservation<'a> {
    counter: &'a AtomicUsize,
    bytes: usize,
}

impl Reservation<'_> {
    /// Bytes this reservation keeps charged until it is dropped.
    #[inline]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Relaxed);
    }
}

/// Owned memory lease attached to shared `Arc`-backed structures (`CachedCadDoc`,
/// `NormalizedScene`, lazy views). Bytes remain charged until the final strong reference drops.
#[derive(Debug)]
#[must_use]
pub struct Lease {
    total: &'static AtomicUsize,
    shared: &'static AtomicUsize,
    bytes: usize,
}

fn atomic_try_add(counter: &AtomicUsize, bytes: usize, limit: usize) -> Result<(), usize> {
    let mut cur = counter.load(Relaxed);
    loop {
        let Some(next) = cur.checked_add(bytes).filter(|&v| v <= limit) else {
            return Err(cur);
        };
        match counter.compare_exchange_weak(cur, next, Relaxed, Relaxed) {
            Ok(_) => return Ok(()),
            Err(actual) => cur = actual,
        }
    }
}

impl Lease {
    #[inline]
    pub const fn zero() -> Self {
        Self {
            total: &TOTAL_RESERVED,
            shared: &SHARED_LIVE,
            bytes: 0,
        }
    }

    fn try_new_on(
        total: &'static AtomicUsize,
        shared: &'static AtomicUsize,
        bytes: usize,
        limit: usize,
    ) -> Result<Self, usize> {
        atomic_try_add(total, bytes, limit)?;
        shared.fetch_add(bytes, Relaxed);
        Ok(Self {
            total,
            shared,
            bytes,
        })
    }

    #[inline]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    /// Resize this shared lease in place without transiently double-charging peak bytes.
    pub fn resize(&mut self, stage: &str, new_bytes: usize) -> Result<(), CadError> {
        if new_bytes <= self.bytes {
            let release = self.bytes - new_bytes;
            if release > 0 {
                self.shared.fetch_sub(release, Relaxed);
                self.total.fetch_sub(release, Relaxed);
                self.bytes = new_bytes;
            }
            return Ok(());
        }
        let grow = new_bytes - self.bytes;
        claim_with_eviction(stage, grow)?;
        self.shared.fetch_add(grow, Relaxed);
        self.bytes = new_bytes;
        Ok(())
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.shared.fetch_sub(self.bytes, Relaxed);
            self.total.fetch_sub(self.bytes, Relaxed);
        }
    }
}

#[inline]
pub fn current_total_reserved() -> usize {
    TOTAL_RESERVED.load(Relaxed)
}

#[inline]
pub fn current_shared_live() -> usize {
    SHARED_LIVE.load(Relaxed)
}

#[cfg(test)]
fn try_claim(counter: &AtomicUsize, bytes: usize, limit: usize) -> Result<Reservation<'_>, usize> {
    atomic_try_add(counter, bytes, limit)?;
    Ok(Reservation { counter, bytes })
}

fn try_claim_total(bytes: usize, limit: usize) -> Result<(), usize> {
    atomic_try_add(&TOTAL_RESERVED, bytes, limit)
}

fn evict_idle_caches_once() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            EVICTING_CACHES.store(false, Release);
        }
    }
    if EVICTING_CACHES
        .compare_exchange(false, true, AcqRel, Acquire)
        .is_err()
    {
        return;
    }
    let _reset = Reset;
    let hooks: Vec<fn()> = CACHE_EVICTION_HOOKS
        .get()
        .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .unwrap_or_default();
    for hook in hooks {
        hook();
    }
}

#[cfg(target_os = "linux")]
fn kb_field(path: &str, name: &str) -> Option<usize> {
    std::fs::read_to_string(path).ok()?.lines().find_map(|s| {
        s.strip_prefix(name)?
            .split_ascii_whitespace()
            .next()?
            .parse::<usize>()
            .ok()?
            .checked_mul(1024)
    })
}

#[cfg(target_os = "linux")]
fn group_available(root: &std::path::Path, membership: &str) -> Option<usize> {
    let relative = membership.lines().find_map(|s| s.strip_prefix("0::/"))?;
    let dir = std::path::Path::new(relative);
    if dir
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    dir.ancestors()
        .filter_map(|ancestor| {
            let path = root.join(ancestor);
            let read = |name| {
                std::fs::read_to_string(path.join(name))
                    .ok()?
                    .trim()
                    .parse::<u64>()
                    .ok()
            };
            let left = read("memory.max")?.saturating_sub(read("memory.current")?);
            usize::try_from(left).ok()
        })
        .min()
}

#[cfg(target_os = "linux")]
fn headroom_cap(configured: usize, already_reserved: usize, os_headroom: usize) -> usize {
    configured.min(already_reserved.saturating_add(os_headroom))
}

#[cfg(target_os = "linux")]
fn available(configured: usize, already_reserved: usize) -> usize {
    use rustix::process::{getrlimit, Resource};
    let mut os_headroom = usize::MAX;
    if let Some(max) = getrlimit(Resource::As).current {
        let used = kb_field("/proc/self/status", "VmSize:").unwrap_or(0);
        let left = usize::try_from(max)
            .unwrap_or(usize::MAX)
            .saturating_sub(used);
        os_headroom = os_headroom.min(left.saturating_sub(32 * MIB));
    }
    let group = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|s| group_available(std::path::Path::new("/sys/fs/cgroup"), &s));
    for free in [group, kb_field("/proc/meminfo", "MemAvailable:")]
        .into_iter()
        .flatten()
    {
        os_headroom = os_headroom.min(free - free / 8);
    }
    headroom_cap(configured, already_reserved, os_headroom)
}

/// Configured working-set budget in bytes: `MAIYULAO_WORKING_SET_MB` / `CADPEEK_WORKING_SET_MB` in whole MiB (default 3072).
pub fn configured_limit() -> usize {
    working_set_budget_bytes()
}

/// The configured budget, tightened on Linux by RLIMIT_AS, the cgroup limit and MemAvailable.
pub fn effective_limit() -> usize {
    if let Some(override_limit) = cad_kernel::request_ctx::memory_limit_override() {
        return override_limit;
    }
    let limit = configured_limit();
    #[cfg(target_os = "linux")]
    let limit = available(limit, TOTAL_RESERVED.load(Relaxed));
    limit
}

fn claim_with_eviction(stage: &str, bytes: usize) -> Result<(), CadError> {
    crate::cache_version::check_cancelled_typed()?;
    if bytes == 0 {
        return Ok(());
    }
    let limit = effective_limit();
    if try_claim_total(bytes, limit).is_ok() {
        return Ok(());
    }
    if SHARED_LIVE.load(Relaxed) > 0 {
        evict_idle_caches_once();
        let retry_limit = effective_limit();
        if try_claim_total(bytes, retry_limit).is_ok() {
            return Ok(());
        }
        let busy = TOTAL_RESERVED.load(Relaxed);
        let shared = SHARED_LIVE.load(Relaxed);
        return Err(CadError::resource_memory_limit(format!(
            "{stage} needs ~{bytes} bytes, {busy} reserved ({shared} shared live), {retry_limit} available budget"
        )));
    }
    let busy = TOTAL_RESERVED.load(Relaxed);
    Err(CadError::resource_memory_limit(format!(
        "{stage} needs ~{bytes} bytes, {busy} reserved, {limit} available budget"
    )))
}

/// Charge an optional scene view without evicting its own scene or other documents.
pub fn try_shared(bytes: usize) -> Option<Lease> {
    if cad_kernel::request_ctx::request_cancelled() {
        return None;
    }
    Lease::try_new_on(&TOTAL_RESERVED, &SHARED_LIVE, bytes, effective_limit()).ok()
}

/// Optional acceleration must not evict shared documents or fonts.
pub fn try_scratch(bytes: usize) -> Option<Reservation<'static>> {
    if cad_kernel::request_ctx::request_cancelled() {
        return None;
    }
    try_claim_total(bytes, effective_limit()).ok()?;
    Some(Reservation { counter: &TOTAL_RESERVED, bytes })
}

pub fn reserve_typed(stage: &str, bytes: usize) -> Result<Reservation<'static>, CadError> {
    claim_with_eviction(stage, bytes)?;
    Ok(Reservation {
        counter: &TOTAL_RESERVED,
        bytes,
    })
}

pub fn reserve(stage: &str, bytes: usize) -> Result<Reservation<'static>, String> {
    reserve_typed(stage, bytes).map_err(String::from)
}

/// Reserve working-set bytes for a shared `Arc`-owned object. Stays billed until the final
/// reference drops the returned [`Lease`].
pub fn reserve_shared(stage: &str, bytes: usize) -> Result<Lease, CadError> {
    if bytes == 0 {
        return Ok(Lease::zero());
    }
    claim_with_eviction(stage, bytes)?;
    SHARED_LIVE.fetch_add(bytes, Relaxed);
    Ok(Lease {
        total: &TOTAL_RESERVED,
        shared: &SHARED_LIVE,
        bytes,
    })
}

pub fn reading(size: u64, dwg: bool) -> Result<Reservation<'static>, CadError> {
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    // Reader-phase working-set bound before `CadDocument` materialization; ASCII DXF measured
    // ~5.8x peak RSS vs raw file bytes (151 MiB DXF -> 876 MiB RSS), whereas x16 falsely rejected
    // valid PDF-imported DXFs. Keep DWG at x12 because compressed DWG streams expand further.
    let estimate = size
        .saturating_mul(if dwg { 12 } else { 6 })
        .saturating_add(if dwg { 32 * MIB } else { 16 * MIB });
    // Compressed drawings may expand far beyond their file size. In a constrained
    // address space allow room for allocator arenas, thread stacks and mappings,
    // checking virtual address headroom without charging virtual arena slack against working-set MB.
    #[cfg(target_os = "linux")]
    if dwg {
        if let Some(max) = rustix::process::getrlimit(rustix::process::Resource::As).current {
            let virtual_bytes = size
                .saturating_mul(192)
                .min(512 * MIB)
                .saturating_add(64 * MIB);
            let used = kb_field("/proc/self/status", "VmSize:").unwrap_or(0);
            let left_as = usize::try_from(max)
                .unwrap_or(usize::MAX)
                .saturating_sub(used)
                .saturating_sub(32 * MIB);
            if virtual_bytes > left_as {
                let busy = TOTAL_RESERVED.load(Relaxed);
                return Err(CadError::resource_memory_limit(format!(
                    "DWG read needs ~{virtual_bytes} bytes, {busy} reserved, {left_as} available budget"
                )));
            }
        }
        return reserve_typed("DWG read", estimate);
    }
    reserve_typed("drawing read", estimate)
}

/// Reader-phase working-set bound for zero-copy mmap PDF inputs. Raw PDF bytes stay backed by
/// the OS page cache rather than heap-duplicated, and decoded entities are governed directly by
/// `CADPEEK_MAX_EXPANDED_ENTITIES` + `CADPEEK_WORKING_SET_MB` (`effective_limit()`).
pub fn reading_pdf(size: u64) -> Result<Reservation<'static>, CadError> {
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    // Reserve lightweight xref / single-page interpretation workspace (capped to 32 MiB) plus
    // virtual address space check for the mmap mapping itself on Linux RLIMIT_AS sandboxes.
    let estimate = size.min(16 * MIB).saturating_add(16 * MIB);
    #[cfg(target_os = "linux")]
    if let Some(max) = rustix::process::getrlimit(rustix::process::Resource::As).current {
        let virtual_bytes = size.saturating_add(32 * MIB);
        let used = kb_field("/proc/self/status", "VmSize:").unwrap_or(0);
        let left_as = usize::try_from(max)
            .unwrap_or(usize::MAX)
            .saturating_sub(used)
            .saturating_sub(32 * MIB);
        if virtual_bytes > left_as {
            let busy = TOTAL_RESERVED.load(Relaxed);
            return Err(CadError::resource_memory_limit(format!(
                "PDF read needs ~{virtual_bytes} bytes, {busy} reserved, {left_as} available budget"
            )));
        }
    }
    reserve_typed("PDF read", estimate)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn simultaneous_claims_do_not_wait_or_overcommit() {
        let count = AtomicUsize::new(0);
        let guard = try_claim(&count, 6, 10).unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                assert_eq!(try_claim(&count, 5, 10).unwrap_err(), 6);
                assert!(try_claim(&count, usize::MAX, usize::MAX).is_err());
                let _rest = try_claim(&count, 4, 10).unwrap();
            });
        });
        assert_eq!(count.load(Relaxed), 6);
        drop(guard);
        assert_eq!(count.load(Relaxed), 0);
    }

    #[test]
    fn reservation_reports_exact_charge_and_releases_it_on_drop() {
        let count = AtomicUsize::new(0);
        // Zero-byte and exact-limit claims are admitted and report what they hold.
        let empty = try_claim(&count, 0, 0).unwrap();
        assert_eq!(empty.bytes(), 0);
        let full = try_claim(&count, 10, 10).unwrap();
        assert_eq!(full.bytes(), 10);
        assert_eq!(count.load(Relaxed), 10);
        // One byte past the limit is refused without charging anything.
        assert_eq!(try_claim(&count, 1, 10).unwrap_err(), 10);
        assert_eq!(count.load(Relaxed), 10);
        drop(full);
        drop(empty);
        assert_eq!(count.load(Relaxed), 0);
        let max = try_claim(&count, usize::MAX, usize::MAX).unwrap();
        assert_eq!(max.bytes(), usize::MAX);
        drop(max);
        assert_eq!(count.load(Relaxed), 0);
    }

    #[test]
    fn shared_lease_charges_until_final_arc_reference_drops() {
        static TEST_TOTAL: AtomicUsize = AtomicUsize::new(0);
        static TEST_SHARED: AtomicUsize = AtomicUsize::new(0);
        let bytes = 4 * MIB;
        let lease = Lease::try_new_on(&TEST_TOTAL, &TEST_SHARED, bytes, 6 * MIB).unwrap();
        assert_eq!(lease.bytes(), bytes);
        let holder_a = std::sync::Arc::new(lease);
        let holder_b = std::sync::Arc::clone(&holder_a);
        assert_eq!(TEST_SHARED.load(Relaxed), bytes);
        assert_eq!(TEST_TOTAL.load(Relaxed), bytes);
        // Exceeding remaining 2 MiB budget must fail while holder_a/holder_b stay alive
        assert_eq!(
            Lease::try_new_on(&TEST_TOTAL, &TEST_SHARED, 3 * MIB, 6 * MIB).unwrap_err(),
            bytes
        );
        // Dropping the first Arc (e.g., cache eviction) must NOT release the lease
        drop(holder_a);
        assert_eq!(TEST_SHARED.load(Relaxed), bytes);
        assert_eq!(TEST_TOTAL.load(Relaxed), bytes);
        // Dropping the final Arc releases both SHARED_LIVE and TOTAL_RESERVED
        drop(holder_b);
        assert_eq!(TEST_SHARED.load(Relaxed), 0);
        assert_eq!(TEST_TOTAL.load(Relaxed), 0);

        // Smoke-check global reserve_shared without assuming other parallel cargo tests are idle
        let global_lease = reserve_shared("shared test object", bytes).unwrap();
        assert_eq!(global_lease.bytes(), bytes);
        assert!(current_shared_live() >= bytes);
        assert!(current_total_reserved() >= bytes);
        drop(global_lease);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parent_cgroup_enforces_limit_for_unlimited_leaf() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("parent/child")).unwrap();
        std::fs::write(root.join("parent/child/memory.max"), "max\n").unwrap();
        std::fs::write(root.join("parent/memory.max"), "200").unwrap();
        std::fs::write(root.join("parent/memory.current"), "150").unwrap();
        assert_eq!(group_available(root, "0::/parent/child\n"), Some(50));
        assert_eq!(group_available(root, "0::/../parent"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn os_headroom_does_not_double_subtract_already_reserved_bytes() {
        // 512 MiB already resident/reserved, 800 MiB remaining OS headroom, 1536 MiB working-set cap:
        // incremental 450 MiB (total 962 MiB <= 1536 MiB, delta 450 MiB <= 800 MiB) must fit,
        // while incremental 900 MiB (exceeds 800 MiB headroom) or 1100 MiB (exceeds 1536 MiB cap) must fail.
        let cap = headroom_cap(1536 * MIB, 512 * MIB, 800 * MIB);
        assert_eq!(cap, 1312 * MIB);
        assert!(512 * MIB + 450 * MIB <= cap);
        assert!(512 * MIB + 900 * MIB > cap);
        let cap_abundant_os = headroom_cap(1536 * MIB, 512 * MIB, 4096 * MIB);
        assert_eq!(cap_abundant_os, 1536 * MIB);
        assert!(512 * MIB + 1100 * MIB > cap_abundant_os);
    }

    #[test]
    fn three_gib_default_budget_admits_234mib_and_blocks_256mib_dwg_read() {
        let limit = crate::runtime_config::DEFAULT_WORKING_SET_MB * MIB;
        assert_eq!(limit, 3072 * MIB);
        with_test_limit(limit, || {
            let _ok_guard = reading((234 * MIB) as u64, true)
                .expect("234 MiB DWG estimate (2840 MiB) must fit within 3 GiB default budget");
            let err = reading((256 * MIB) as u64, true)
                .expect_err("256 MiB DWG estimate (3104 MiB) must be blocked above 3 GiB budget");
            assert!(err.to_string().contains("ResourceLimitExceeded"), "unexpected error: {err}");
        });
    }
}
