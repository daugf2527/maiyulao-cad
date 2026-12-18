//! Machine-readable command & parameter schema introspection for `maiyulao-cad`.
//!
//! Single source of truth: delegates 100% to `cad_plugin_api::command_spec`.

use crate::CORE_VERSION;
use serde_json::Value;

/// Top-level CLI introspection schema (`10` primary commands + `16` legacy aliases).
pub fn build_top_schema() -> Value {
    let mut val = cad_plugin_api::generate_cli_schema_json();
    if let Some(obj) = val.as_object_mut() {
        obj.insert("version".into(), Value::String(CORE_VERSION.to_string()));
    }
    crate::mcp_stdio::enrich_top_cli_schema(&mut val);
    val
}

/// Detailed CLI schema for any primary, meta, domain, or legacy command.
pub fn build_command_schema(cmd: &str) -> Result<Value, String> {
    let mut val = cad_plugin_api::generate_command_cli_schema_json(cmd)?;
    crate::mcp_stdio::enrich_command_cli_schema(cmd, &mut val);
    Ok(val)
}
