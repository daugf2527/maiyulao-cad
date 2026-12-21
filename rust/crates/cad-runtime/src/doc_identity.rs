//! Document identity (`doc_id`) contract shared by every read verb.
//!
//! * Without an XREF closure, `doc_id` is the host `FileVersion` token
//!   (`<32 lowercase hex>-<bytes>`), byte-identical to the v11.3.1 `snapshot_version`.
//! * With a closure, `doc_id` is `v2:` followed by the 32-hex xxh3-128 digest of a
//!   domain-tagged serde_json tuple. Closure paths are encoded relative to the host
//!   directory, so moving the whole closure keeps the value while any child content
//!   change alters it.
//! * The v1 composite token (built from absolute paths) is still accepted for cursors
//!   and expected versions until 11.5 (see [`ACCEPTS_LEGACY_V1_CURSORS`]).
//! * Responses carry the field directly after `ok`, written by [`attach_agent_fields`].
//!
//! Everything here is a pure function over strings and values: no I/O, no clocks,
//! no tracing and no domain vocabulary.

use serde_json::Value;

/// Top-level response field that carries the document identity.
pub const DOC_ID_FIELD: &str = "doc_id";
/// Prefix of a closure-aware identity.
pub const DOC_ID_V2_PREFIX: &str = "v2:";
/// Domain tag hashed in front of every closure digest.
pub const DOC_ID_V2_DOMAIN: &str = "maiyulao-doc-id-v2";
/// Closure key of the host drawing itself.
pub const HOST_KEY: &str = ".";
/// Closure key of a target that cannot be expressed relative to the host directory.
pub const OUTSIDE_KEY: &str = "<outside>";
/// Closure key of a reference that was not resolved or was blocked by the sandbox.
pub const MISSING_KEY: &str = "<missing>";
/// Whether a v1 composite token is still accepted as an expected version or cursor
/// binding. Only releases before 11.5 accept it; later releases report changed input.
pub const ACCEPTS_LEGACY_V1_CURSORS: bool = false;

/// XREF sandbox policy class. Only the class enters the digest, never the
/// directory carried by a strict policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyKind {
    Disabled,
    AllowLocal,
    StrictDir,
}

impl PolicyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::AllowLocal => "allow_local",
            Self::StrictDir => "strict_dir",
        }
    }
}

/// One `parent -> raw -> resolved` XREF edge of a closure, with every path already
/// normalized by [`normalize_closure_key`] (or set to [`HOST_KEY`] / [`MISSING_KEY`]).
/// `child_token` is the resolved child's `FileVersion` token when it could be read.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ClosureEdge {
    pub parent_key: String,
    pub raw: String,
    pub resolved_key: String,
    pub child_token: Option<String>,
}

/// Rewrite Windows verbatim prefixes (`\\?\UNC\` becomes `\\`, `\\?\` is dropped)
/// and unify separators to `/`.
fn unify_separators(path: &str) -> String {
    let path = match path.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(path).to_owned(),
    };
    path.replace('\\', "/")
}

/// Split a `/`-separated path into its root and the remainder. Roots are a UNC
/// `//server/share`, a drive (`X:/`, or `X:` when drive-relative, case kept), the
/// POSIX `/`, or empty for a relative path.
fn split_root(path: &str) -> (&str, &str) {
    if let Some(unc) = path.strip_prefix("//") {
        let server_end = unc.find('/').unwrap_or(unc.len());
        let share_start = (server_end + 1).min(unc.len());
        let share_end = unc[share_start..].find('/').map_or(unc.len(), |i| share_start + i);
        return path.split_at(2 + share_end);
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return path.split_at(if bytes.get(2) == Some(&b'/') { 3 } else { 2 });
    }
    if path.starts_with('/') {
        return path.split_at(1);
    }
    ("", path)
}

/// Lexical clean-up: drop empty and `.` components; `..` removes a preceding
/// normal component and is kept otherwise.
fn lexical_components(rest: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." if out.last().is_some_and(|last| *last != "..") => {
                out.pop();
            }
            _ => out.push(part),
        }
    }
    out
}

/// Express `target` relative to `host_dir` as a `/`-separated key, using only string
/// operations (no filesystem access, no case folding). Returns [`HOST_KEY`] when both
/// name the same location and [`OUTSIDE_KEY`] when no relative path exists (different
/// roots, or a host remainder that still climbs through `..`).
pub fn normalize_closure_key(host_dir: &str, target: &str) -> String {
    let host = unify_separators(host_dir);
    let target = unify_separators(target);
    let (host_root, host_rest) = split_root(&host);
    let (target_root, target_rest) = split_root(&target);
    if host_root != target_root {
        return OUTSIDE_KEY.to_owned();
    }
    let host_parts = lexical_components(host_rest);
    let target_parts = lexical_components(target_rest);
    let common = host_parts
        .iter()
        .zip(&target_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let climb = &host_parts[common..];
    // A remaining `..` names a directory this function cannot see, so no lexical
    // path leads back down from it.
    if climb.contains(&"..") {
        return OUTSIDE_KEY.to_owned();
    }
    let parts: Vec<&str> = std::iter::repeat_n("..", climb.len())
        .chain(target_parts[common..].iter().copied())
        .collect();
    if parts.is_empty() {
        HOST_KEY.to_owned()
    } else {
        parts.join("/")
    }
}

/// Closure-aware identity: `v2:` plus the xxh3-128 digest of the serde_json tuple
/// `(domain, host_token, policy, sorted edges, incomplete)`. Serializing the tuple keeps
/// field boundaries unambiguous even when raw XREF paths contain separators.
pub fn doc_id_v2(host_token: &str, policy: PolicyKind, edges: &[ClosureEdge], incomplete: bool) -> String {
    let mut tuples: Vec<(&str, &str, &str, Option<&str>)> = edges
        .iter()
        .map(|e| {
            (
                e.parent_key.as_str(),
                e.raw.as_str(),
                e.resolved_key.as_str(),
                e.child_token.as_deref(),
            )
        })
        .collect();
    tuples.sort_unstable();
    let bytes = serde_json::to_vec(&(DOC_ID_V2_DOMAIN, host_token, policy.as_str(), &tuples, incomplete))
        .expect("a tuple of strings, options and booleans always serializes");
    format!("{DOC_ID_V2_PREFIX}{:032x}", xxhash_rust::xxh3::xxh3_128(&bytes))
}

/// The identity a response reports: the host token itself when the dependency
/// record is empty, the v2 closure digest otherwise.
pub fn derive_doc_id(
    host_token: &str,
    policy: PolicyKind,
    edges: &[ClosureEdge],
    incomplete: bool,
    deps_empty: bool,
) -> String {
    if deps_empty {
        host_token.to_owned()
    } else {
        doc_id_v2(host_token, policy, edges, incomplete)
    }
}

/// Whether a caller-supplied identity still names the current document. A `v2:` value
/// and any value for a closure-free document must match exactly; an unprefixed value
/// for a document with a closure is a v1 composite token and matches `legacy_v1` only
/// while [`ACCEPTS_LEGACY_V1_CURSORS`] holds.
pub fn doc_id_accepts(expected: &str, current_doc_id: &str, legacy_v1: Option<&str>) -> bool {
    if expected.starts_with(DOC_ID_V2_PREFIX) || !current_doc_id.starts_with(DOC_ID_V2_PREFIX) {
        return expected == current_doc_id;
    }
    ACCEPTS_LEGACY_V1_CURSORS && legacy_v1 == Some(expected)
}

/// Write the agent-facing identity into a response object: `doc_id` goes right after
/// `ok` (index 0 when there is no `ok`), an existing `doc_id` is updated in place, and
/// `None` writes JSON null. Non-object values are left untouched. CLI and MCP must
/// write `doc_id` only through this function so both transports keep the same key
/// order under `preserve_order`.
/// Also mirrors degraded_reasons into degraded_hints (see agent_hints).
pub fn attach_agent_fields(value: &mut serde_json::Value, doc_id: Option<&str>) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    let v = doc_id.map_or(Value::Null, |s| Value::String(s.to_owned()));
    if let Some(slot) = obj.get_mut(DOC_ID_FIELD) {
        *slot = v;
    } else {
        let idx = obj.keys().position(|k| k == "ok").map_or(0, |i| i + 1);
        obj.shift_insert(idx, DOC_ID_FIELD.to_owned(), v);
    }
    crate::agent_hints::attach_degraded_hints(value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HOST_TOKEN: &str = "0123456789abcdef0123456789abcdef-42";

    fn edge(parent: &str, raw: &str, resolved: &str, child: Option<&str>) -> ClosureEdge {
        ClosureEdge {
            parent_key: parent.to_owned(),
            raw: raw.to_owned(),
            resolved_key: resolved.to_owned(),
            child_token: child.map(str::to_owned),
        }
    }

    fn sample_edges() -> Vec<ClosureEdge> {
        vec![
            edge(HOST_KEY, r".\Landscaping_REV1.dwg", "Landscaping_REV1.dwg", Some("00112233445566778899aabbccddeeff-35568")),
            edge(HOST_KEY, "missing.dwg", MISSING_KEY, None),
        ]
    }

    fn keys(value: &Value) -> Vec<&str> {
        value.as_object().expect("object").keys().map(String::as_str).collect()
    }

    #[test]
    fn normalize_posix_child() {
        assert_eq!(normalize_closure_key("/p", "/p/x/a.dwg"), "x/a.dwg");
    }

    #[test]
    fn normalize_parent_traversal() {
        assert_eq!(normalize_closure_key("/p/h", "/p/shared/c.dwg"), "../shared/c.dwg");
    }

    #[test]
    fn normalize_windows_verbatim() {
        assert_eq!(normalize_closure_key(r"\\?\C:\p", r"\\?\C:\p\x\a.dwg"), "x/a.dwg");
        // 宿主目录与子图只有一侧带 \\?\ 前缀时仍属同一根
        assert_eq!(normalize_closure_key(r"C:\p", r"\\?\C:\p\x\a.dwg"), "x/a.dwg");
    }

    #[test]
    fn normalize_unc_verbatim() {
        assert_eq!(
            normalize_closure_key(r"\\?\UNC\srv\share\p", r"\\?\UNC\srv\share\p\x.dwg"),
            "x.dwg"
        );
        assert_eq!(
            normalize_closure_key(r"\\srv\share\p", r"\\?\UNC\srv\share\q\y.dwg"),
            "../q/y.dwg"
        );
    }

    #[test]
    fn normalize_cross_root_is_outside() {
        assert_eq!(normalize_closure_key(r"C:\p", r"D:\p\a.dwg"), OUTSIDE_KEY);
        assert_eq!(normalize_closure_key(r"\\srv\a\p", r"\\srv\b\p\x.dwg"), OUTSIDE_KEY);
        assert_eq!(normalize_closure_key("/p", "rel/x.dwg"), OUTSIDE_KEY);
    }

    #[test]
    fn normalize_preserves_case() {
        assert_eq!(normalize_closure_key("/P", "/P/Sub/A.DWG"), "Sub/A.DWG");
        assert_eq!(normalize_closure_key("/p", "/P/a.dwg"), "../P/a.dwg");
    }

    #[test]
    fn normalize_same_location_is_host_key() {
        assert_eq!(normalize_closure_key("/p/h", "/p/h"), HOST_KEY);
        assert_eq!(normalize_closure_key("/p/h/", "/p/./h"), HOST_KEY);
    }

    #[test]
    fn normalize_unknown_parent_is_outside() {
        // 宿主目录剩余部分里的 .. 指向未知目录名，无法再走回目标
        assert_eq!(normalize_closure_key("../h", "x/a.dwg"), OUTSIDE_KEY);
        // 公共的前导 .. 可以抵消，余下部分正常相对化
        assert_eq!(normalize_closure_key("../h", "../x/a.dwg"), "../x/a.dwg");
        assert_eq!(normalize_closure_key("/p/h/sub/..", "/p/h/c.dwg"), "c.dwg");
    }

    #[test]
    fn policy_kind_strings() {
        assert_eq!(PolicyKind::Disabled.as_str(), "disabled");
        assert_eq!(PolicyKind::AllowLocal.as_str(), "allow_local");
        assert_eq!(PolicyKind::StrictDir.as_str(), "strict_dir");
    }

    #[test]
    fn doc_id_v2_golden() {
        assert_eq!(
            doc_id_v2(HOST_TOKEN, PolicyKind::StrictDir, &sample_edges(), false),
            "v2:e048cb6c22b8ab30ec4228f31b76e1e2"
        );
    }

    #[test]
    fn doc_id_v2_format() {
        let id = doc_id_v2(HOST_TOKEN, PolicyKind::AllowLocal, &sample_edges(), true);
        assert!(id.starts_with(DOC_ID_V2_PREFIX), "{id}");
        assert_eq!(id.len(), 35, "{id}");
        assert!(
            id[DOC_ID_V2_PREFIX.len()..]
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
            "{id}"
        );
    }

    #[test]
    fn separator_injection_does_not_collide() {
        // 每组两种边集合在“分隔符拼接”编码下会得到相同字节，元组序列化必须区分
        let pairs = [
            (
                vec![edge(HOST_KEY, "a|b", MISSING_KEY, None)],
                vec![edge(HOST_KEY, "a", MISSING_KEY, None), edge(HOST_KEY, "b", MISSING_KEY, None)],
            ),
            (
                vec![edge("p=>q", "r", "x.dwg", Some("t"))],
                vec![edge("p", "q=>r", "x.dwg", Some("t"))],
            ),
            (
                vec![edge("p", "a\",\"b", "c", None)],
                vec![edge("p\",\"a", "b", "c", None)],
            ),
            (
                vec![edge(HOST_KEY, "a\nb", MISSING_KEY, None)],
                vec![edge(HOST_KEY, "a", MISSING_KEY, None), edge(HOST_KEY, "b", MISSING_KEY, None)],
            ),
        ];
        for (left, right) in pairs {
            assert_ne!(left, right);
            assert_ne!(
                doc_id_v2(HOST_TOKEN, PolicyKind::AllowLocal, &left, false),
                doc_id_v2(HOST_TOKEN, PolicyKind::AllowLocal, &right, false),
                "{left:?} vs {right:?}"
            );
        }
    }

    #[test]
    fn every_component_changes_digest() {
        let edges = sample_edges();
        let base = doc_id_v2(HOST_TOKEN, PolicyKind::StrictDir, &edges, false);
        let mut variants = vec![
            doc_id_v2("0123456789abcdef0123456789abcdef-43", PolicyKind::StrictDir, &edges, false),
            doc_id_v2(HOST_TOKEN, PolicyKind::AllowLocal, &edges, false),
            doc_id_v2(HOST_TOKEN, PolicyKind::Disabled, &edges, false),
            doc_id_v2(HOST_TOKEN, PolicyKind::StrictDir, &edges, true),
        ];
        let changes: [fn(&mut ClosureEdge); 5] = [
            |e| e.parent_key = "sub/host.dwg".to_owned(),
            |e| e.raw = "Landscaping_REV2.dwg".to_owned(),
            |e| e.resolved_key = "../Landscaping_REV1.dwg".to_owned(),
            |e| e.child_token = Some("ffeeddccbbaa99887766554433221100-35568".to_owned()),
            |e| e.child_token = None,
        ];
        for change in changes {
            let mut changed = edges.clone();
            change(&mut changed[0]);
            assert_ne!(changed, edges);
            variants.push(doc_id_v2(HOST_TOKEN, PolicyKind::StrictDir, &changed, false));
        }
        for (i, v) in variants.iter().enumerate() {
            assert_ne!(*v, base, "variant {i}");
        }
    }

    #[test]
    fn edge_order_is_irrelevant() {
        let edges = sample_edges();
        let reversed: Vec<ClosureEdge> = edges.iter().rev().cloned().collect();
        assert_ne!(edges, reversed);
        assert_eq!(
            doc_id_v2(HOST_TOKEN, PolicyKind::StrictDir, &edges, false),
            doc_id_v2(HOST_TOKEN, PolicyKind::StrictDir, &reversed, false)
        );
    }

    #[test]
    fn derive_returns_host_token_when_deps_empty() {
        let edges = sample_edges();
        assert_eq!(
            derive_doc_id(HOST_TOKEN, PolicyKind::StrictDir, &edges, true, true).as_bytes(),
            HOST_TOKEN.as_bytes()
        );
        assert_eq!(
            derive_doc_id(HOST_TOKEN, PolicyKind::Disabled, &[], false, true),
            HOST_TOKEN
        );
        assert_eq!(
            derive_doc_id(HOST_TOKEN, PolicyKind::StrictDir, &edges, false, false),
            doc_id_v2(HOST_TOKEN, PolicyKind::StrictDir, &edges, false)
        );
    }

    #[test]
    fn accepts_matrix() {
        let v2 = doc_id_v2(HOST_TOKEN, PolicyKind::StrictDir, &sample_edges(), false);
        let other_v2 = doc_id_v2(HOST_TOKEN, PolicyKind::AllowLocal, &sample_edges(), false);
        let legacy = "ffffffffffffffffffffffffffffffff-42";
        let other_token = "0123456789abcdef0123456789abcdef-41";
        // v2 值只与当前 doc_id 逐字节比较
        assert!(doc_id_accepts(&v2, &v2, Some(legacy)));
        assert!(!doc_id_accepts(&other_v2, &v2, Some(legacy)));
        // 无闭包文档：无前缀值与宿主 token 比较
        assert!(doc_id_accepts(HOST_TOKEN, HOST_TOKEN, None));
        assert!(!doc_id_accepts(other_token, HOST_TOKEN, None));
        // 含闭包文档：11.4.x 窗口内接受 v1 复合 token，11.5+ 拒绝并报 InputChanged
        assert_eq!(
            doc_id_accepts(legacy, &v2, Some(legacy)),
            ACCEPTS_LEGACY_V1_CURSORS
        );
        assert!(!doc_id_accepts(other_token, &v2, Some(legacy)));
        assert!(!doc_id_accepts(legacy, &v2, None));
        // 闭包消失后，旧 v2 值不再匹配宿主 token
        assert!(!doc_id_accepts(&v2, HOST_TOKEN, None));
    }

    #[test]
    fn legacy_window_follows_version() {
        let mut parts = env!("CARGO_PKG_VERSION")
            .split('.')
            .map(|p| p.parse::<u32>().expect("numeric version component"));
        let major = parts.next().expect("major version");
        let minor = parts.next().expect("minor version");
        assert_eq!(ACCEPTS_LEGACY_V1_CURSORS, (major, minor) < (11, 5));
    }

    #[test]
    fn attach_after_ok() {
        let mut value = json!({"ok": true, "a": 1});
        attach_agent_fields(&mut value, Some(HOST_TOKEN));
        assert_eq!(keys(&value), ["ok", DOC_ID_FIELD, "a"]);
        assert_eq!(value[DOC_ID_FIELD], HOST_TOKEN);
    }

    #[test]
    fn attach_after_ok_not_first() {
        let mut value = json!({"snapshot_version": "x", "ok": true});
        attach_agent_fields(&mut value, Some("x"));
        assert_eq!(keys(&value), ["snapshot_version", "ok", DOC_ID_FIELD]);
        assert_eq!(value[DOC_ID_FIELD], "x");
    }

    #[test]
    fn attach_without_ok_at_front() {
        let mut value = json!({"inspect": {}});
        attach_agent_fields(&mut value, Some(HOST_TOKEN));
        assert_eq!(keys(&value), [DOC_ID_FIELD, "inspect"]);
    }

    #[test]
    fn attach_existing_updates_in_place() {
        let mut value = json!({"ok": true, "a": 1, "doc_id": "old"});
        attach_agent_fields(&mut value, Some("new"));
        assert_eq!(keys(&value), ["ok", "a", DOC_ID_FIELD]);
        assert_eq!(value[DOC_ID_FIELD], "new");
    }

    #[test]
    fn attach_none_writes_null() {
        let mut value = json!({"ok": true, "files": []});
        attach_agent_fields(&mut value, None);
        assert_eq!(keys(&value), ["ok", DOC_ID_FIELD, "files"]);
        assert!(value.as_object().expect("object").contains_key(DOC_ID_FIELD));
        assert!(value[DOC_ID_FIELD].is_null());
    }

    #[test]
    fn attach_non_object_is_noop() {
        for original in [json!([1, 2]), json!("text"), json!(null), json!(3)] {
            let mut value = original.clone();
            attach_agent_fields(&mut value, Some(HOST_TOKEN));
            assert_eq!(value, original);
        }
    }

    /// 期望的 degraded_hints 条目：码与 message 取注册表，suggested_call 为 null
    fn hint(reason: &str) -> Value {
        let code = cad_plugin_api::reason_codes::classify(reason);
        json!({"reason_code": code.as_str(), "message": code.message(), "suggested_call": null})
    }

    #[test]
    fn attach_agent_fields_adds_hints_after_reasons() {
        let mut value = json!({"ok": true, "degraded_reasons": ["missing_xrefs(2)"], "z": 1});
        attach_agent_fields(&mut value, Some(HOST_TOKEN));
        assert_eq!(keys(&value), ["ok", DOC_ID_FIELD, "degraded_reasons", "degraded_hints", "z"]);
        assert_eq!(value[DOC_ID_FIELD], HOST_TOKEN);
        assert_eq!(value["degraded_reasons"], json!(["missing_xrefs(2)"]));
        assert_eq!(value["degraded_hints"], json!([hint("missing_xrefs(2)")]));
        assert_eq!(value["degraded_hints"][0]["reason_code"], "missing_xrefs");
    }

    #[test]
    fn attach_existing_doc_id_still_adds_hints() {
        // 已带 doc_id 的结果（如单布局 inspect）原位更新 doc_id 后仍生成 hints
        let mut value = json!({
            "ok": true,
            "doc_id": "old",
            "a": 1,
            "degraded_reasons": ["xref_blocked_by_sandbox(1)", "cancelled"],
            "z": 1
        });
        attach_agent_fields(&mut value, Some("new"));
        assert_eq!(keys(&value), ["ok", DOC_ID_FIELD, "a", "degraded_reasons", "degraded_hints", "z"]);
        assert_eq!(value[DOC_ID_FIELD], "new");
        assert_eq!(
            value["degraded_hints"],
            json!([hint("xref_blocked_by_sandbox(1)"), hint("cancelled")])
        );
        // 再次写入是不动点
        let before = value.clone();
        attach_agent_fields(&mut value, Some("new"));
        assert_eq!(serde_json::to_string(&value).unwrap(), serde_json::to_string(&before).unwrap());
    }
}
