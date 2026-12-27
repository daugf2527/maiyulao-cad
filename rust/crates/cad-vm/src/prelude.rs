//! Internal resumable built-ins compiled once from `prelude.js`.
use super::Program;
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

pub(super) const SOURCE: &str = include_str!("prelude.js");

static PROGRAM: OnceLock<std::result::Result<Program, String>> = OnceLock::new();
static HASH: OnceLock<String> = OnceLock::new();

pub(super) fn hash() -> String {
    HASH.get_or_init(|| super::hex_lower(&Sha256::digest(SOURCE.as_bytes())))
        .clone()
}

pub(super) fn program() -> Result<&'static Program> {
    match PROGRAM.get_or_init(|| super::compiler::compile_prelude().map_err(|e| format!("{e:#}"))) {
        Ok(p) => Ok(p),
        Err(e) => anyhow::bail!("internal prelude compilation failed: {e}"),
    }
}
