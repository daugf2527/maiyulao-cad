//! One cumulative allowance for curve unions and deterministic closed-loop work budgets
//! across noding, contour preparation, strict containment, and Boolean overlays.
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;

/// Deterministic work-unit conversion per configured virtual millisecond (`0` `Instant::now()`).
pub(super) const WORK_UNITS_PER_MS: u64 = 2_000;

fn parse_env_u64(primary: &str, alias: &str) -> Option<u64> {
    std::env::var(primary)
        .ok()
        .or_else(|| std::env::var(alias).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn parse_env_usize(primary: &str, alias: &str) -> Option<usize> {
    std::env::var(primary)
        .ok()
        .or_else(|| std::env::var(alias).ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
}

pub(super) fn has_custom_loop_budget() -> bool {
    parse_env_u64("MAIYULAO_CAD_LOOP_WORK_BUDGET", "CADPEEK_LOOP_WORK_BUDGET").is_some()
        || parse_env_u64("MAIYULAO_CAD_LOOP_BUDGET_MS", "CADPEEK_LOOP_BUDGET_MS").is_some()
        || parse_env_usize("MAIYULAO_CAD_LOOP_MAX_CONTOURS", "CADPEEK_LOOP_MAX_CONTOURS").is_some()
}

/// Deterministic per-file closed-loop construction budget (Issue `#34`).
///
/// Never calls `Instant::now()` so results remain 100% deterministic across runs and platforms:
/// - `MAIYULAO_CAD_LOOP_WORK_BUDGET` / `CADPEEK_LOOP_WORK_BUDGET`: direct work-unit cap.
/// - `MAIYULAO_CAD_LOOP_BUDGET_MS` / `CADPEEK_LOOP_BUDGET_MS`: deterministic `ms * WORK_UNITS_PER_MS` cap.
/// - `MAIYULAO_CAD_LOOP_MAX_CONTOURS` / `CADPEEK_LOOP_MAX_CONTOURS`: max closed-contour cap.
/// - Unset (default): unlimited cumulative work budget so normal corpus drawings run at full fidelity.
pub(super) struct LoopWorkBudget {
    budget_ms: Option<u64>,
    work_limit: Option<u64>,
    max_contours: Option<usize>,
    used: AtomicU64,
    exceeded: AtomicBool,
    first_stage: OnceLock<&'static str>,
}

impl Default for LoopWorkBudget {
    fn default() -> Self {
        Self::from_env()
    }
}

impl LoopWorkBudget {
    pub(super) fn from_env() -> Self {
        let budget_ms = parse_env_u64("MAIYULAO_CAD_LOOP_BUDGET_MS", "CADPEEK_LOOP_BUDGET_MS");
        let explicit_work =
            parse_env_u64("MAIYULAO_CAD_LOOP_WORK_BUDGET", "CADPEEK_LOOP_WORK_BUDGET");
        let work_limit = match (explicit_work, budget_ms) {
            (Some(w), Some(ms)) => Some(w.min(ms.saturating_mul(WORK_UNITS_PER_MS))),
            (Some(w), None) => Some(w),
            (None, Some(ms)) => Some(ms.saturating_mul(WORK_UNITS_PER_MS)),
            (None, None) => None,
        };
        let max_contours =
            parse_env_usize("MAIYULAO_CAD_LOOP_MAX_CONTOURS", "CADPEEK_LOOP_MAX_CONTOURS");
        let budget = Self {
            budget_ms,
            work_limit,
            max_contours,
            used: AtomicU64::new(0),
            exceeded: AtomicBool::new(false),
            first_stage: OnceLock::new(),
        };
        if work_limit == Some(0) || max_contours == Some(0) {
            budget.trip("initial_budget_zero");
        }
        budget
    }

    #[inline]
    pub(super) fn is_active(&self) -> bool {
        self.work_limit.is_some() || self.max_contours.is_some()
    }

    #[inline]
    pub(super) fn is_exceeded(&self) -> bool {
        self.exceeded.load(Relaxed)
    }

    #[inline]
    pub(super) fn work_used(&self) -> u64 {
        self.used.load(Relaxed)
    }

    #[inline]
    pub(super) fn work_limit(&self) -> Option<u64> {
        self.work_limit
    }

    #[inline]
    pub(super) fn virtual_elapsed_ms(&self) -> Option<u64> {
        if !self.is_active() && !self.is_exceeded() {
            return None;
        }
        let u = self.work_used();
        Some(if u == 0 { 0 } else { u.div_ceil(WORK_UNITS_PER_MS) })
    }

    #[inline]
    pub(super) fn remaining_work(&self) -> Option<u64> {
        let limit = self.work_limit?;
        if self.is_exceeded() {
            return Some(0);
        }
        Some(limit.saturating_sub(self.used.load(Relaxed)))
    }

    pub(super) fn trip(&self, stage: &'static str) {
        let _ = self.first_stage.set(stage);
        self.exceeded.store(true, Relaxed);
    }

    pub(super) fn charge_work(&self, units: u64, stage: &'static str) -> bool {
        if self.is_exceeded() {
            return false;
        }
        let before = self.used.fetch_add(units, Relaxed);
        if let Some(limit) = self.work_limit {
            if before > limit || units > limit.saturating_sub(before) {
                self.trip(stage);
                return false;
            }
        }
        true
    }

    pub(super) fn check_contour_count(&self, count: usize, stage: &'static str) -> bool {
        if self.is_exceeded() {
            return false;
        }
        if let Some(max_c) = self.max_contours {
            if count > max_c {
                self.trip(stage);
                return false;
            }
        }
        true
    }

    pub(super) fn format_exceeded_reason(&self) -> Option<String> {
        if !self.is_exceeded() {
            return None;
        }
        let stage = self.first_stage.get().copied().unwrap_or("loop_solver");
        let used = self.work_used();
        let mut parts = Vec::with_capacity(4);
        if let Some(ms) = self.budget_ms {
            parts.push(format!("budget_ms={ms}"));
        }
        if let Some(limit) = self.work_limit {
            parts.push(format!("work_limit={limit}"));
        }
        if let Some(mc) = self.max_contours {
            parts.push(format!("max_contours={mc}"));
        }
        parts.push(format!("work_used={used}"));
        parts.push(format!("stage={stage}"));
        Some(format!("loop_budget_exceeded({})", parts.join(",")))
    }
}

pub(super) struct OverlayBudget {
    pub(super) limit: usize,
    used: AtomicUsize,
    pub(super) loop_work: LoopWorkBudget,
}

impl Default for OverlayBudget {
    fn default() -> Self {
        let limit = std::env::var("CADPEEK_OVERLAY_POINT_BUDGET")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(128 * super::MAX_OVERLAY_CONIC_POINTS)
            .min(usize::MAX - 1);
        Self {
            limit,
            used: AtomicUsize::new(0),
            loop_work: LoopWorkBudget::from_env(),
        }
    }
}

impl OverlayBudget {
    pub(super) fn exhausted(&self) -> bool {
        self.used.load(Relaxed) > self.limit
    }

    pub(super) fn charge(&self, points: usize) -> bool {
        // This component cannot fit even in an empty allowance. Refuse it
        // before spending anything, leaving independent layers intact.
        if points > self.limit {
            crate::cad_trace!("area.overlay_budget","limit"=>self.limit,
                "used"=>self.used.load(Relaxed),"requested"=>points,
                "exceeded"=>true,"reason"=>"component_exceeds_limit");
            return false;
        }
        // Keep the exhausted sentinel sticky across concurrent component charges.
        let mut before = self.used.load(Relaxed);
        loop {
            if before > self.limit {
                return false;
            }
            let next = before.saturating_add(points).min(self.limit + 1);
            match self.used.compare_exchange_weak(before, next, Relaxed, Relaxed) {
                Ok(_) => break,
                Err(observed) => before = observed,
            }
        }
        let fits = points <= self.limit - before;
        if !fits || points > super::MAX_OVERLAY_CONIC_POINTS {
            crate::cad_trace!("area.overlay_budget","limit"=>self.limit,"used"=>before,
                "requested"=>points,"exceeded"=>!fits);
        }
        fits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

#[test]
fn concurrent_charges_share_one_allowance() {
    let budget = OverlayBudget {
        limit: 1024,
        used: AtomicUsize::new(0),
        loop_work: LoopWorkBudget::default(),
    };
    let accepted: usize = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| (0..512).filter(|_| budget.charge(1)).count()))
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).sum()
    });
    assert_eq!(accepted, budget.limit);
    assert!(budget.exhausted());
}

#[test]
fn cumulative_and_overflow() {
    let b = OverlayBudget {
        limit: 12,
        used: AtomicUsize::new(0),
        loop_work: LoopWorkBudget::default(),
    };
    assert!(b.charge(7));
    assert!(!b.charge(usize::MAX));
    assert!(b.charge(5));
    assert!(!b.exhausted());
    assert!(!b.charge(1));
    assert!(b.exhausted() && !b.charge(0));
}
}
