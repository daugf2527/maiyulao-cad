//! `cad-runtime` (Layer 1): Domain-agnostic runtime infrastructure for `maiyulao-cad`.
//!
//! Strictly depends only on Layer 0 crates (`cad-kernel`, `cad-plugin-api`) and
//! general-purpose standard/utility crates — zero dependency on `scene_ir`, `rich_ir`,
//! `render`, `domains`, or L5 shells (`mcp_stdio` / CLI / PyO3).

#[doc(hidden)]
pub use serde_json as __serde_json;

pub mod agent_hints;
pub mod block_defs;
pub mod cache_version;
pub mod cad_trace;
pub mod compute_pool;
pub mod curve_cache;
pub mod doc_identity;
pub mod runtime_config;
pub mod error_classify;
pub mod memory_budget;
pub mod path_policy;
pub mod presentation;
pub mod rule_pack_ctx;

pub use error_classify::{BlockedObject, CadError, CadErrorCode};
