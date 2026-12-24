//! Single workspace source of truth for the ablation switches:
//! - [`domain_lexicons_disabled`] (domain-lexicon ablation);
//! - [`project_consistency_disabled`] (project consistency checks of directory and sheet-set
//!   audits).
//!
//! This crate sits below `cad-runtime` and never reads the environment: the host injects the
//! `RuntimeConfig` values through [`register_ablation_source`]. Until it does, both switches are
//! off.
//!
//! All domain hook registries (`cad_protocol`, `doc_loader`, `decode_ctx`, `protocol`,
//! `render`, `batch_frames`, `format_units`) consult [`domain_lexicons_disabled`] at the
//! registry/dispatch boundary so individual domain provider implementations stay free of
//! scattered ablation checks and cannot forget to honor ablation.

use std::sync::OnceLock;

/// Values of the ablation switches; the default leaves everything enabled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AblationSwitches {
    pub domain_lexicons_disabled: bool,
    pub project_consistency_disabled: bool,
}

static SOURCE: OnceLock<fn() -> AblationSwitches> = OnceLock::new();

/// Set where the switches come from; only the first call takes effect. `source` runs once, on the
/// first query after registration rather than here, so a Python host can still set the variables
/// between `import` and its first call.
pub fn register_ablation_source(source: fn() -> AblationSwitches) {
    let _ = SOURCE.set(source);
}

/// Cached once so hot cell-level loops stay cheap and the switches never change mid-process.
#[inline]
fn switches() -> AblationSwitches {
    static CACHED: OnceLock<AblationSwitches> = OnceLock::new();
    SOURCE.get().map_or_else(AblationSwitches::default, |source| *CACHED.get_or_init(source))
}

/// Returns `true` when domain-lexicon ablation is active.
#[inline]
pub fn domain_lexicons_disabled() -> bool {
    switches().domain_lexicons_disabled
}

/// Returns `true` when the project consistency checks of `audit <dir>` / `audit <x.dst>` are
/// turned off.
#[inline]
pub fn project_consistency_disabled() -> bool {
    switches().project_consistency_disabled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_are_off_until_a_source_is_registered() {
        assert!(!domain_lexicons_disabled());
        assert!(!project_consistency_disabled());
    }
}
