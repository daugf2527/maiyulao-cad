//! Single workspace source of truth for ablation switches read from the environment:
//! - `MAIYULAO_DISABLE_DOMAIN_LEXICONS` (domain-lexicon ablation, see [`domain_lexicons_disabled`]);
//! - `MAIYULAO_DISABLE_PROJECT_CONSISTENCY` (project consistency checks of directory and sheet-set
//!   audits, see [`project_consistency_disabled`]).
//!
//! All domain hook registries (`cad_protocol`, `doc_loader`, `decode_ctx`, `protocol`,
//! `render`, `batch_frames`, `format_units`) consult [`domain_lexicons_disabled`] at the
//! registry/dispatch boundary so individual domain provider implementations stay free of
//! scattered ablation checks and cannot forget to honor ablation.

use std::sync::OnceLock;

/// Truthy environment flag: `1`, `true`, `yes` or `on` (trimmed, case-insensitive).
fn env_flag(var: &str) -> bool {
    std::env::var(var).ok().is_some_and(|v| {
        let s = v.trim();
        s == "1"
            || s.eq_ignore_ascii_case("true")
            || s.eq_ignore_ascii_case("yes")
            || s.eq_ignore_ascii_case("on")
    })
}

/// Returns `true` when domain-lexicon ablation is active via
/// `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1` (or legacy aliases
/// `MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN=1` / `MAIYULAO_NO_TITLEBLOCK_LEXICON=1`).
///
/// Cached once via `OnceLock` so hot cell-level loops avoid repeated `getenv` calls
/// and POSIX `environ` races under concurrent MCP / PyO3 threads.
#[inline]
pub fn domain_lexicons_disabled() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| {
        [
            "MAIYULAO_DISABLE_DOMAIN_LEXICONS",
            "MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN",
            "MAIYULAO_NO_TITLEBLOCK_LEXICON",
        ]
        .into_iter()
        .any(env_flag)
    })
}

/// Returns `true` when `MAIYULAO_DISABLE_PROJECT_CONSISTENCY=1` turns off the project
/// consistency checks of `audit <dir>` / `audit <x.dst>`. Cached once via `OnceLock` like
/// [`domain_lexicons_disabled`].
#[inline]
pub fn project_consistency_disabled() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| env_flag("MAIYULAO_DISABLE_PROJECT_CONSISTENCY"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ablation_flag_defaults_false_when_unset() {
        if std::env::var_os("MAIYULAO_DISABLE_DOMAIN_LEXICONS").is_none()
            && std::env::var_os("MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN").is_none()
            && std::env::var_os("MAIYULAO_NO_TITLEBLOCK_LEXICON").is_none()
        {
            assert!(!domain_lexicons_disabled());
        }
    }

    #[test]
    fn project_consistency_flag_defaults_false_when_unset() {
        if std::env::var_os("MAIYULAO_DISABLE_PROJECT_CONSISTENCY").is_none() {
            assert!(!project_consistency_disabled());
        }
    }
}
