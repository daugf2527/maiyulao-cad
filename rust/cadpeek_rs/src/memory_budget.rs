//! Non-blocking admission estimates. Third-party allocations still need OS isolation
//! for a hard bound. No caller waits for another worker to return its reservation.
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const MIB: usize = 1 << 20;
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
#[must_use]
pub(crate) struct Reservation<'a> {
    counter: &'a AtomicUsize,
    bytes: usize,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Relaxed);
    }
}

fn try_claim(counter: &AtomicUsize, bytes: usize, limit: usize) -> Result<Reservation<'_>, usize> {
    counter.fetch_update(Relaxed, Relaxed, |n| {
        n.checked_add(bytes).filter(|&v| v <= limit)
    })?;
    Ok(Reservation { counter, bytes })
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
fn available(configured: usize) -> usize {
    use rustix::process::{getrlimit, Resource};
    let mut limit = configured;
    if let Some(max) = getrlimit(Resource::As).current {
        let used = kb_field("/proc/self/status", "VmSize:").unwrap_or(0);
        let left = usize::try_from(max)
            .unwrap_or(usize::MAX)
            .saturating_sub(used);
        limit = limit.min(left.saturating_sub(32 * MIB));
    }
    let group = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|s| group_available(std::path::Path::new("/sys/fs/cgroup"), &s));
    for free in [group, kb_field("/proc/meminfo", "MemAvailable:")]
        .into_iter()
        .flatten()
    {
        limit = limit.min(free - free / 8);
    }
    limit
}

pub(crate) fn reserve(stage: &str, bytes: usize) -> Result<Reservation<'static>, String> {
    crate::cache_version::check_cancelled()?;
    let limit = crate::parse_cache_budget_bytes("CADPEEK_WORKING_SET_MB", 2048);
    #[cfg(target_os = "linux")]
    let limit = available(limit);
    try_claim(&IN_FLIGHT, bytes, limit).map_err(|busy| {
        format!("ResourceLimitExceeded: {stage} needs ~{bytes} bytes, {busy} reserved, {limit} available budget")
    })
}

pub(crate) fn reading(size: u64, dwg: bool) -> Result<Reservation<'static>, String> {
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let estimate = size
        .saturating_mul(if dwg { 40 } else { 16 })
        .saturating_add(16 * MIB);
    // Compressed drawings may expand far beyond their file size. In a constrained
    // address space allow room for allocator arenas, thread stacks and mappings.
    #[cfg(target_os = "linux")]
    if dwg
        && rustix::process::getrlimit(rustix::process::Resource::As)
            .current
            .is_some()
    {
        let virtual_bytes = size
            .saturating_mul(192)
            .min(512 * MIB)
            .saturating_add(64 * MIB);
        return reserve("DWG read", estimate.max(virtual_bytes));
    }
    reserve("drawing read", estimate)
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
}
