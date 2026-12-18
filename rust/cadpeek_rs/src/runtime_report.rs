//! Runtime configuration reported by doctor --json.

use crate::mcp_stdio::{
    mcp_output_capacity_bytes, mcp_result_limit_bytes, structured_output_enabled, McpProtocol,
};
use serde_json::{json, Map, Value};

/// Whether the Windows file-stamp identity fast path is on. The Windows file-stamp fast path is
/// deferred until native timing data exists.
pub const IDENTITY_FASTPATH: bool = false;

/// The keys `doctor --json` appends after `cjk_font_detected`, in output order: identity_fastpath,
/// cache_budgets, xref_policy, mcp and ablation. Values come from the same functions the
/// runtime uses; budgets are whole MiB and no value is a path. `measure_disk_cache` is supplied
/// by the CLI, which owns the measure disk cache.
pub fn doctor_runtime_fields(measure_disk_cache: bool) -> Map<String, Value> {
    let policy = crate::fidelity_ext::current_xref_sandbox_policy(std::path::Path::new("."));
    let protocols: Vec<&str> = McpProtocol::SUPPORTED.iter().map(|p| p.as_str()).collect();
    let mut fields = Map::new();
    fields.insert("identity_fastpath".into(), json!(IDENTITY_FASTPATH));
    fields.insert(
        "cache_budgets".into(),
        json!({
            "doc_cache_mb": crate::doc_loader::doc_cache_budget_bytes() >> 20,
            "scene_cache_mb": crate::scene_ir::scene_cache_budget_bytes() >> 20,
            "working_set_mb": crate::memory_budget::configured_limit() >> 20,
            "working_set_effective_mb": crate::memory_budget::effective_limit() >> 20,
            "xref_scene_cache": crate::scene_ir::xref_scene_cache_enabled(),
            "measure_disk_cache": measure_disk_cache,
        }),
    );
    fields.insert(
        "xref_policy".into(),
        json!(crate::doc_identity::PolicyKind::from(&policy).as_str()),
    );
    fields.insert(
        "mcp".into(),
        json!({
            "protocol_versions": protocols,
            "default_protocol": McpProtocol::default().as_str(),
            "result_limit_mb": mcp_result_limit_bytes() >> 20,
            "output_limit_mb": mcp_output_capacity_bytes() >> 20,
            "structured": structured_output_enabled(),
        }),
    );
    fields.insert(
        "ablation".into(),
        json!({
            "domain_lexicons_disabled": crate::domain_lexicons_disabled(),
            "verify_content": crate::cache_version::verify_content_enabled(),
        }),
    );
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(map: &Map<String, Value>) -> Vec<&str> {
        map.keys().map(String::as_str).collect()
    }

    fn object<'a>(fields: &'a Map<String, Value>, key: &str) -> &'a Map<String, Value> {
        assert!(fields.contains_key(key), "missing {key}");
        fields[key].as_object().unwrap_or_else(|| panic!("{key} is not an object"))
    }

    /// Key order and value types only: the values follow the environment of the test process.
    #[test]
    fn doctor_runtime_fields_have_fixed_key_order() {
        for measure_disk_cache in [false, true] {
            let fields = doctor_runtime_fields(measure_disk_cache);
            assert_eq!(
                keys(&fields),
                ["identity_fastpath", "cache_budgets", "xref_policy", "mcp", "ablation"]
            );
            assert_eq!(fields.get("identity_fastpath"), Some(&Value::Bool(IDENTITY_FASTPATH)));

            let budgets = object(&fields, "cache_budgets");
            assert_eq!(
                keys(budgets),
                [
                    "doc_cache_mb",
                    "scene_cache_mb",
                    "working_set_mb",
                    "working_set_effective_mb",
                    "xref_scene_cache",
                    "measure_disk_cache",
                ]
            );
            for key in ["doc_cache_mb", "scene_cache_mb", "working_set_mb", "working_set_effective_mb"] {
                assert!(budgets[key].is_u64(), "cache_budgets.{key} is not an unsigned integer");
            }
            assert!(budgets["xref_scene_cache"].is_boolean());
            assert_eq!(budgets.get("measure_disk_cache"), Some(&Value::Bool(measure_disk_cache)));

            assert!(fields.contains_key("xref_policy"));
            let policy = fields["xref_policy"].as_str();
            assert!(
                policy.is_some_and(|p| ["disabled", "allow_local", "strict_dir"].contains(&p)),
                "xref_policy is not a policy class: {policy:?}"
            );

            let mcp = object(&fields, "mcp");
            assert_eq!(
                keys(mcp),
                ["protocol_versions", "default_protocol", "result_limit_mb", "output_limit_mb", "structured"]
            );
            let versions = mcp["protocol_versions"].as_array().expect("protocol_versions is an array");
            assert!(!versions.is_empty() && versions.iter().all(Value::is_string));
            assert!(mcp["default_protocol"].is_string());
            assert!(versions.contains(&mcp["default_protocol"]), "default protocol is not supported");
            assert!(mcp["result_limit_mb"].is_u64());
            assert!(mcp["output_limit_mb"].is_u64());
            assert!(mcp["structured"].is_boolean());

            let ablation = object(&fields, "ablation");
            assert_eq!(keys(ablation), ["domain_lexicons_disabled", "verify_content"]);
            assert!(ablation["domain_lexicons_disabled"].is_boolean());
            assert!(ablation["verify_content"].is_boolean());
        }
    }
}
