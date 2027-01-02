//! P1 Fidelity Extensions:
//! 1. Recursive External Reference (XREF) path resolution & cycle-guarded loader.
//! 2. 3D `MESH` / `POLYFACE` / `POLYGONMESH` / `3DFACE` 2D wireframe projection.
//! 3. `ACAD_PROXY_ENTITY` / `Extended` / `Unknown` AcGi stream & DXF fallback extractor.
//! 4. Chunked unlimited-vertex polyline stroke helper (removes 8192-vertex cap).

use crate::decode_ctx::DocDecodeCtx;
use crate::transform::Mat4;
use crate::{build_layer_states, build_text_style_map, load_cad_doc, LayerState};
use acadrust::entities::proxy_graphics::{
    CheckedProxyGraphicRecord, CheckedProxyGraphics, ProxyGraphicCommand,
};
use acadrust::entities::ExtendedEntityData;
use acadrust::types::Vector3;
use acadrust::{CadDocument, EntityType};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use cad_kernel::request_ctx::{
    allow_external_xrefs_enabled, enter_allow_external_xrefs, set_allow_external_xrefs,
    ExternalXrefsGuard,
};

mod proxy_annotation;
pub use proxy_annotation::{
    cap_proxy_text_height, should_skip_proxy_stub_text, ProxyAnnotation, ProxyAnnotations,
};

/// Default maximum recursion depth when resolving nested external references.
pub const DEFAULT_XREF_MAX_DEPTH: usize = 4;

/// Maximum number of deduplicated 2D wireframe edges emitted for a single mesh entity.
pub const MAX_MESH_WIREFRAME_EDGES: usize = 200_000;

/// Default overlapping vertex chunk size for unlimited polyline stroking.
pub const DEFAULT_POLYLINE_CHUNK_SIZE: usize = 4096;

// ============================================================================
// 1. Recursive External Reference (XREF) Resolver
// ============================================================================

/// A resolved external reference drawing with precomputed layer/text-style tables
/// and recursively resolved nested child XREFs.
#[derive(Clone)]
pub struct ResolvedXref {
    pub block_name: String,
    pub raw_xref_path: String,
    pub resolved_path: PathBuf,
    pub is_overlay: bool,
    pub doc: Arc<CadDocument>,
    pub decode_ctx: Arc<DocDecodeCtx>,
    pub layer_states: HashMap<String, LayerState>,
    pub text_styles: HashMap<String, (f64, f64)>,
    pub children: Vec<ResolvedXref>,
}

/// Resolution status report for a single XREF block record in a CAD document.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct XrefStatusItem {
    pub block_name: String,
    pub raw_xref_path: String,
    pub resolved_path: Option<String>,
    pub found: bool,
    pub is_overlay: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocked_by_sandbox: bool,
}

#[derive(Clone)]
struct CachedXrefDoc {
    doc: Arc<CadDocument>,
    decode_ctx: Arc<DocDecodeCtx>,
    layer_states: HashMap<String, LayerState>,
    text_styles: HashMap<String, (f64, f64)>,
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_windows_absolute(normalized: &str) -> bool {
    let bytes = normalized.as_bytes();
    (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/')
        || normalized.starts_with("//")
}

fn parent_search_dir(parent_path: &Path) -> PathBuf {
    if parent_path.is_dir() {
        return parent_path.to_path_buf();
    }
    match parent_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn find_file_in_dir(dir: &Path, filename: &str) -> Option<PathBuf> {
    if filename.is_empty() || !dir.is_dir() {
        return None;
    }
    let direct = dir.join(filename);
    if direct.is_file() {
        return Some(direct);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            if name.eq_ignore_ascii_case(filename) {
                return Some(path);
            }
        }
    }
    None
}

/// Infer the CAD project root for the opt-in `project_root` XREF sandbox.
///
/// Real project folders often keep sub-drawings in child directories (e.g.
/// `project/安全设施/S-56.dwg`) whose XREFs climb back to the project root with `..\TK.dwg`.
/// Walk up from `parent_dir` while each directory in the chain directly contains at least one
/// `.dwg` file (bounded to 4 levels) and root the sandbox at the highest such directory.
///
/// This widens what XREFs, images and underlays may read to every DWG-bearing ancestor, so it
/// is only used when the user asks for it with `CADPEEK_XREF_SANDBOX=project_root`; the
/// default and the explicit `strict` / `same_dir` / `same_dir_or_subdir` policies keep the
/// parent drawing's own directory as the root.
fn infer_cad_project_root(parent_dir: &Path) -> PathBuf {
    fn dir_has_dwg(dir: &Path) -> bool {
        fs::read_dir(dir).ok().is_some_and(|entries| {
            entries.flatten().any(|e| {
                let p = e.path();
                p.is_file()
                    && p.extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("dwg"))
            })
        })
    }
    let mut root = parent_dir.to_path_buf();
    if !dir_has_dwg(&root) {
        return root;
    }
    let mut cur = root.clone();
    for _ in 0..4 {
        let Some(up) = cur.parent() else {
            break;
        };
        if up.as_os_str().is_empty() || !dir_has_dwg(up) {
            break;
        }
        root = up.to_path_buf();
        cur = up.to_path_buf();
    }
    root
}

/// Security policy governing External Reference (XREF) filesystem resolution.
///
/// Configured globally via `CADPEEK_XREF_SANDBOX`:
/// - `"disabled"` / `"off"` / `"0"` / `"none"`: zero disk probing (default for untrusted HTTP uploads)
/// - `"strict:<dir>"`: canonicalized path must remain strictly inside `<dir>` and have a CAD extension
/// - unset / `"strict"` / `"same_dir"` / `"same_dir_or_subdir"`: canonicalized path must remain
///   strictly inside the parent drawing's directory
/// - `"project_root"`: like `"strict"`, rooted at the inferred CAD project root (opt-in widening)
/// - `"allow"`: local CLI resolution (still restricted to CAD drawing extensions `.dwg`/`.dxf`/`.dwt`)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XrefSandboxPolicy {
    Disabled,
    StrictDir(PathBuf),
    AllowLocal,
}

/// Only the policy class enters `doc_id`, never the directory of a strict policy.
impl From<&XrefSandboxPolicy> for crate::doc_identity::PolicyKind {
    fn from(policy: &XrefSandboxPolicy) -> Self {
        match policy {
            XrefSandboxPolicy::Disabled => Self::Disabled,
            XrefSandboxPolicy::AllowLocal => Self::AllowLocal,
            XrefSandboxPolicy::StrictDir(_) => Self::StrictDir,
        }
    }
}

fn is_allowed_xref_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|ext| {
            ext.eq_ignore_ascii_case("dwg")
                || ext.eq_ignore_ascii_case("dxf")
                || ext.eq_ignore_ascii_case("dwt")
        })
        .unwrap_or(false)
}

fn is_allowed_underlay_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ["pdf", "dwf", "dwfx", "dgn"].iter().any(|known| ext.eq_ignore_ascii_case(known)))
}

fn is_allowed_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|ext| {
            ext.eq_ignore_ascii_case("png")
                || ext.eq_ignore_ascii_case("jpg")
                || ext.eq_ignore_ascii_case("jpeg")
                || ext.eq_ignore_ascii_case("bmp")
                || ext.eq_ignore_ascii_case("tif")
                || ext.eq_ignore_ascii_case("tiff")
                || ext.eq_ignore_ascii_case("gif")
                || ext.eq_ignore_ascii_case("webp")
        })
        .unwrap_or(false)
}

/// Read the active XREF sandbox policy (`V6-15`: defaults to `SameDirOrSubdir` = `StrictDir(parent)`).
///
/// Priority:
/// 1. Explicit CLI `--allow-external-xrefs` -> `AllowLocal`
/// 2. `CADPEEK_XREF_ROOT=<dir>` -> `StrictDir(dir)`
/// 3. `CADPEEK_XREF_SANDBOX`:
///    - `"allow"` / `"allow_local"` -> `AllowLocal`
///    - `"disabled"` / `"off"` / `"0"` / `"none"` -> `Disabled`
///    - `"strict"` / `"same_dir"` / `"same_dir_or_subdir"` / unset / empty -> `StrictDir(parent_dir)`
///    - `"project_root"` -> `StrictDir(inferred project root)` (opt-in, see `infer_cad_project_root`)
///    - `"strict:<dir>"` -> `StrictDir(dir)`
pub fn current_xref_sandbox_policy(parent_path: &Path) -> XrefSandboxPolicy {
    if allow_external_xrefs_enabled() {
        return XrefSandboxPolicy::AllowLocal;
    }
    let cfg = cad_runtime::runtime_config::RuntimeConfig::from_env();
    if let Some(root_env) = cfg.xref_root {
        let rt = root_env.trim();
        if !rt.is_empty() {
            return XrefSandboxPolicy::StrictDir(PathBuf::from(rt));
        }
    }
    parse_xref_sandbox_value(cfg.xref_sandbox.as_deref(), parent_path)
}

/// Map a `CADPEEK_XREF_SANDBOX` value to its policy. The default and every explicit strict
/// spelling stay rooted at the parent drawing's directory; only `project_root` widens it.
fn parse_xref_sandbox_value(raw: Option<&str>, parent_path: &Path) -> XrefSandboxPolicy {
    let trimmed = raw.map_or("", str::trim);
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("strict")
        || trimmed.eq_ignore_ascii_case("same_dir")
        || trimmed.eq_ignore_ascii_case("same_dir_or_subdir")
    {
        return XrefSandboxPolicy::StrictDir(parent_search_dir(parent_path));
    }
    if trimmed.eq_ignore_ascii_case("project_root") {
        return XrefSandboxPolicy::StrictDir(infer_cad_project_root(&parent_search_dir(parent_path)));
    }
    if trimmed.eq_ignore_ascii_case("allow") || trimmed.eq_ignore_ascii_case("allow_local") {
        return XrefSandboxPolicy::AllowLocal;
    }
    if trimmed.eq_ignore_ascii_case("disabled")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed == "0"
        || trimmed.eq_ignore_ascii_case("none")
    {
        return XrefSandboxPolicy::Disabled;
    }
    if let Some(rest) = trimmed
        .strip_prefix("strict:")
        .or_else(|| trimmed.strip_prefix("STRICT:"))
    {
        let dir = rest.trim();
        if !dir.is_empty() {
            return XrefSandboxPolicy::StrictDir(PathBuf::from(dir));
        }
        return XrefSandboxPolicy::StrictDir(parent_search_dir(parent_path));
    }
    // Fail-closed on unrecognized policy values.
    XrefSandboxPolicy::Disabled
}

fn is_path_traversal_outside_root(normalized: &str, parent_dir: &Path, root: &Path) -> bool {
    let has_parent_hop = normalized.split('/').any(|seg| seg == "..");
    if let Ok(canon_root) = fs::canonicalize(root) {
        if !normalized.is_empty() && !normalized.starts_with('/') && !is_windows_absolute(normalized) {
            let rel = parent_dir.join(normalized);
            if let Ok(canon_cand) = fs::canonicalize(&rel) {
                // Canonical path resolved on disk: allow unconditionally iff inside `canon_root` (`P1-E`, `ADV61-17`).
                return !canon_cand.starts_with(&canon_root);
            }
        }
        if has_parent_hop {
            // Syntactic check relative to `canon_root` when target does not exist on disk
            // so valid in-sandbox sibling paths (`sub/../shared/missing.dxf`) are distinguished
            // from true root escapes (`../../outside.dxf`) without leaking existence via basename fallback.
            let initial_depth: i32 = fs::canonicalize(parent_dir)
                .ok()
                .and_then(|cp| cp.strip_prefix(&canon_root).ok().map(|r| r.components().count() as i32))
                .unwrap_or(0);
            let mut depth = initial_depth;
            for seg in normalized.split('/') {
                if seg.is_empty() || seg == "." {
                    continue;
                }
                if seg == ".." {
                    depth -= 1;
                    if depth < 0 {
                        return true;
                    }
                } else {
                    depth += 1;
                }
            }
        }
    } else if has_parent_hop {
        return true;
    }
    false
}

fn validate_candidate_with_ext(
    candidate: &Path,
    policy: &XrefSandboxPolicy,
    ext_ok: fn(&Path) -> bool,
) -> Option<PathBuf> {
    if !candidate.is_file() || !ext_ok(candidate) {
        return None;
    }
    match policy {
        XrefSandboxPolicy::Disabled => None,
        XrefSandboxPolicy::AllowLocal => Some(canonicalize_best_effort(candidate)),
        XrefSandboxPolicy::StrictDir(root) => {
            let canon_root = fs::canonicalize(root).ok()?;
            let canon_cand = fs::canonicalize(candidate).ok()?;
            if canon_cand.starts_with(&canon_root) {
                Some(canon_cand)
            } else {
                None
            }
        }
    }
}

/// Lexically resolve `.`/`..` in an absolute path and test containment within `root`
/// without touching the filesystem for the candidate (never leaks target existence).
/// The root is canonicalized first — mirroring `validate_candidate_with_ext` — so a
/// relative root (e.g. `.` when the host drawing was opened via a relative path) is
/// anchored to the process cwd instead of comparing as an empty prefix, and UNC
/// prefix components (server/share) participate in the comparison.
fn absolute_path_within_root(abs_normalized: &str, root: &Path) -> bool {
    use std::path::Component;
    let abs_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());

    fn normalized_components(p: &Path) -> Option<Vec<std::ffi::OsString>> {
        let mut stack: Vec<std::ffi::OsString> = Vec::new();
        let mut prefix_len = 0usize;
        for comp in p.components() {
            match comp {
                Component::Prefix(pre) => {
                    stack.push(pre.as_os_str().to_os_string());
                    prefix_len = 1;
                }
                Component::RootDir => {}
                Component::CurDir => {}
                Component::ParentDir => {
                    // `..` at the filesystem root (or a bare UNC share) is a no-op,
                    // not an escape: `/a/../../x` resolves to `/x` and may
                    // legitimately re-enter the sandbox.
                    if stack.len() > prefix_len {
                        stack.pop();
                    }
                }
                Component::Normal(seg) => stack.push(seg.to_os_string()),
            }
        }
        Some(stack)
    }

    let cand = normalized_components(Path::new(abs_normalized));
    let root_segs = normalized_components(&abs_root);
    let (Some(cand), Some(root_segs)) = (cand, root_segs) else {
        return false;
    };
    cand.len() >= root_segs.len() && cand[..root_segs.len()] == root_segs[..]
}

fn resolve_external_path_inner(
    raw_path: &str,
    parent_path: &Path,
    policy: &XrefSandboxPolicy,
    ext_ok: fn(&Path) -> bool,
) -> Result<PathBuf, &'static str> {
    if matches!(policy, XrefSandboxPolicy::Disabled) {
        return Err("disabled");
    }
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("empty_decoded_path");
    }
    let normalized = trimmed.replace('\\', "/");

    // (1) Exact path only in AllowLocal mode (never probe arbitrary host paths in StrictDir).
    if matches!(policy, XrefSandboxPolicy::AllowLocal) {
        let direct = Path::new(&normalized);
        if let Some(valid) = validate_candidate_with_ext(direct, policy, ext_ok) {
            return Ok(valid);
        }
    }

    let parent_dir = parent_search_dir(parent_path);

    // Block explicit `..` parent traversal escaping the sandbox root (`V6-15`) without leaking target existence.
    if let XrefSandboxPolicy::StrictDir(ref root) = policy {
        if is_path_traversal_outside_root(&normalized, &parent_dir, root) {
            return Err("sandbox_traversal");
        }
    }

    // (2) Relative to parent_path.parent().
    if !normalized.starts_with('/') && !is_windows_absolute(&normalized) {
        let rel = parent_dir.join(&normalized);
        if let Some(valid) = validate_candidate_with_ext(&rel, policy, ext_ok) {
            return Ok(valid);
        }
    }

    let missed = if normalized.starts_with('/') {
        // An absolute path only violates the sandbox when it escapes the sandbox
        // root; a path inside the root that simply does not exist is a missing
        // file, not a sandbox block — mislabelling it sends users debugging
        // sandbox configuration when the xref file is just absent. `..` segments
        // are resolved lexically first so `/root/../outside` cannot fake containment.
        match policy {
            XrefSandboxPolicy::StrictDir(root) => {
                if absolute_path_within_root(&normalized, root) {
                    "unresolved"
                } else {
                    "sandbox_absolute"
                }
            }
            _ => "unresolved",
        }
    } else {
        "unresolved"
    };
    // Extract basename robustly even for Windows drive/UNC paths on POSIX.
    let basename = normalized
        .rsplit('/')
        .find(|seg| !seg.is_empty()).ok_or(missed)?;
    if basename == "." || basename == ".." {
        return Err(missed);
    }

    // (3) Basename in parent directory (with case-insensitive fallback).
    if let Some(found) = find_file_in_dir(&parent_dir, basename) {
        if let Some(valid) = validate_candidate_with_ext(&found, policy, ext_ok) {
            return Ok(valid);
        }
    }

    // (4) Language-agnostic sibling subfolder lookup: prioritize standard `xref/` then
    //     deterministically scan immediate subdirectories (bounded to 64) under `parent_dir`.
    for sub in ["xref", "XREF"] {
        let sub_dir = parent_dir.join(sub);
        if let Some(found) = find_file_in_dir(&sub_dir, basename) {
            if let Some(valid) = validate_candidate_with_ext(&found, policy, ext_ok) {
                return Ok(valid);
            }
        }
    }
    if let Ok(entries) = fs::read_dir(&parent_dir) {
        let mut subdirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for path in subdirs.into_iter().take(64) {
            if let Some(found) = find_file_in_dir(&path, basename) {
                if let Some(valid) = validate_candidate_with_ext(&found, policy, ext_ok) {
                    return Ok(valid);
                }
            }
        }
    }

    Err(missed)
}

/// Resolve an XREF path stored in a DWG/DXF `BlockRecord` against `parent_path`
/// under an explicit [`XrefSandboxPolicy`].
pub fn resolve_xref_path_with_policy(
    raw_path: &str,
    parent_path: &Path,
    policy: &XrefSandboxPolicy,
) -> Option<PathBuf> {
    resolve_external_path_inner(raw_path, parent_path, policy, is_allowed_xref_extension).ok()
}

/// Resolve an XREF path stored in a DWG/DXF `BlockRecord` against `parent_path`,
/// honoring `CADPEEK_XREF_SANDBOX`.
pub fn resolve_xref_path(raw_path: &str, parent_path: &Path) -> Option<PathBuf> {
    let policy = current_xref_sandbox_policy(parent_path);
    resolve_xref_path_with_policy(raw_path, parent_path, &policy)
}

/// Resolve the file of a PDF, DWF or DGN underlay by the same rules as an external reference.
pub fn resolve_external_underlay_path(raw_path: &str, parent_path: &Path) -> Option<PathBuf> {
    let policy = current_xref_sandbox_policy(parent_path);
    resolve_external_path_inner(raw_path, parent_path, &policy, is_allowed_underlay_extension).ok()
}

/// Resolve an attached raster `IMAGE` path against `parent_path`, honoring `CADPEEK_XREF_SANDBOX`
/// and restricting allowed extensions to raster image formats (rejecting system files like `/etc/passwd`).
pub fn resolve_external_image_path(raw_path: &str, parent_path: &Path) -> Option<PathBuf> {
    let policy = current_xref_sandbox_policy(parent_path);
    resolve_external_path_inner(raw_path, parent_path, &policy, is_allowed_image_extension).ok()
}

/// A local block can retain its original library name in the path field.
/// Only the attachment and overlay flags authorize external file lookup.
pub fn is_xref_block(br: &acadrust::tables::BlockRecord) -> bool {
    br.flags.is_xref || br.flags.is_xref_overlay
}

/// Report resolved vs missing vs sandbox-blocked XREFs for all external-reference block records in `doc`.
pub fn collect_xref_status_rs(doc: &CadDocument, parent_path: &Path) -> Vec<XrefStatusItem> {
    let policy = current_xref_sandbox_policy(parent_path);
    let mut items = Vec::new();
    for br in doc.block_records.iter() {
        if !is_xref_block(br) {
            continue;
        }
        let lookup = resolve_external_path_inner(&br.xref_path, parent_path, &policy, is_allowed_xref_extension);
        let blocked_by_sandbox = match lookup {
            Err("disabled") => !br.xref_path.trim().is_empty(),
            Err("sandbox_traversal" | "sandbox_absolute") => true,
            _ => false,
        };
        let resolved = lookup.ok();
        crate::cad_trace!(
            "xref.sandbox",
            "block" => &br.name,
            "raw_path" => &br.xref_path,
            "found" => resolved.is_some(),
            "blocked_by_sandbox" => blocked_by_sandbox,
            "is_overlay" => br.flags.is_xref_overlay
        );
        items.push(XrefStatusItem {
            block_name: br.name.clone(),
            raw_xref_path: br.xref_path.clone(),
            resolved_path: resolved.as_ref().map(|p| p.to_string_lossy().into_owned()),
            found: resolved.is_some(),
            is_overlay: br.flags.is_xref_overlay,
            blocked_by_sandbox,
        });
    }
    items
}

/// Recursively resolve and load external references (XREFs) from `doc`.
///
/// Guards against circular XREF graphs via a canonicalized ancestor `HashSet<PathBuf>`,
/// honors `CADPEEK_XREF_SANDBOX`, and caps recursion at `max_depth` (`DEFAULT_XREF_MAX_DEPTH = 4`).
pub fn resolve_xrefs_rs(
    doc: &CadDocument,
    parent_path: &Path,
    max_depth: usize,
) -> Vec<ResolvedXref> {
    let policy = current_xref_sandbox_policy(parent_path);
    resolve_xrefs_tracked(doc, parent_path, max_depth, &policy, None, None)
}

/// Child XREF versions and missing targets recorded with a request identity (see
/// [`XrefDependencies::child_snapshot`]).
#[derive(Clone, PartialEq)]
pub struct XrefChildSnapshot {
    versions: Vec<(PathBuf, crate::cache_version::FileVersion)>,
    missing: Vec<String>,
}

/// Keep resolution decisions (including missing files) separate from file contents.
/// A new sibling can take precedence even when the old target has not changed.
#[derive(Default)]
pub struct XrefDependencies {
    paths: Vec<(PathBuf, String, Option<PathBuf>)>,
    versions: HashMap<PathBuf, crate::cache_version::FileVersion>,
    pub incomplete: bool,
}

impl XrefDependencies {
    pub fn is_current(&self, policy: &XrefSandboxPolicy) -> bool {
        crate::cad_trace::count_identity(crate::cad_trace::IdentityCounter::XrefReplays, 1);
        // Child hashes are timed inside FileVersion::read; time only the path replay here.
        let timer = crate::cad_trace::identity_timer();
        let paths_current = self.paths.iter().all(|(parent, raw, old)| {
            !cad_kernel::request_ctx::request_cancelled()
                && resolve_xref_path_with_policy(raw, parent, policy)
                    .map(|p| canonicalize_best_effort(&p)) == *old
        });
        crate::cad_trace::add_identity_elapsed(timer);
        paths_current && {
            let _child = crate::cad_trace::child_read_scope();
            self.versions.iter().all(|(path, version)| version.unchanged(path))
        }
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Order-independent view of the recorded child versions and missing targets, compared
    /// within one request to notice an XREF rewritten mid-request (no hashing, not counted).
    pub fn child_snapshot(&self) -> XrefChildSnapshot {
        let mut versions: Vec<(PathBuf, crate::cache_version::FileVersion)> =
            self.versions.iter().map(|(path, version)| (path.clone(), *version)).collect();
        versions.sort_by(|a, b| a.0.cmp(&b.0));
        let mut missing: Vec<String> = self
            .paths
            .iter()
            .filter(|(_, _, resolved)| resolved.is_none())
            .map(|(_, raw, _)| raw.clone())
            .collect();
        missing.sort();
        missing.dedup();
        XrefChildSnapshot { versions, missing }
    }

    /// Document identity (see `doc_identity`): the host token when nothing was recorded,
    /// otherwise the `v2:` digest of the closure with every path relative to the host
    /// directory. Each call counts one `identity_computes`.
    ///
    /// `host_path` must be the same `PathBuf` that was passed to `resolve_xrefs_tracked`, in
    /// `scene_host_path` form: the parent directory canonicalized by `std::fs::canonicalize`
    /// with the file name appended. Child targets are canonicalized by
    /// `canonicalize_best_effort`, the same fs::canonicalize source, so host and child keys
    /// share one root. When canonicalization falls back to the raw path,
    /// `normalize_closure_key` may record an edge as `<outside>` (roots compare
    /// case-sensitively and a `..` after the root is not collapsed): the value stays
    /// deterministic but is no longer invariant under relocation.
    pub fn doc_id(
        &self,
        host: crate::cache_version::FileVersion,
        policy: &XrefSandboxPolicy,
        host_path: &Path,
    ) -> String {
        crate::cad_trace::count_identity(crate::cad_trace::IdentityCounter::IdentityComputes, 1);
        let timer = crate::cad_trace::identity_timer();
        if self.paths.is_empty() && self.versions.is_empty() {
            crate::cad_trace::add_identity_elapsed(timer);
            return host.token();
        }
        let host_dir = host_path
            .parent()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default();
        let key = |p: &Path| {
            if p == host_path {
                crate::doc_identity::HOST_KEY.to_owned()
            } else {
                crate::doc_identity::normalize_closure_key(&host_dir, &p.to_string_lossy())
            }
        };
        let edges: Vec<crate::doc_identity::ClosureEdge> = self
            .paths
            .iter()
            .map(|(parent, raw, resolved)| crate::doc_identity::ClosureEdge {
                parent_key: key(parent),
                raw: raw.clone(),
                resolved_key: resolved
                    .as_deref()
                    .map_or_else(|| crate::doc_identity::MISSING_KEY.to_owned(), &key),
                child_token: resolved
                    .as_ref()
                    .and_then(|p| self.versions.get(p))
                    .map(|version| version.token()),
            })
            .collect();
        let doc_id = crate::doc_identity::derive_doc_id(
            &host.token(),
            crate::doc_identity::PolicyKind::from(policy),
            &edges,
            self.incomplete,
            false,
        );
        crate::cad_trace::add_identity_elapsed(timer);
        doc_id
    }

    /// `doc_id` together with the legacy v1 token (only when XREFs were recorded) from a
    /// single derivation; the legacy token is not counted on its own.
    pub fn identity(
        &self,
        host: crate::cache_version::FileVersion,
        policy: &XrefSandboxPolicy,
        host_path: &Path,
    ) -> (String, Option<String>) {
        (
            self.doc_id(host, policy, host_path),
            (!self.is_empty()).then(|| self.legacy_v1_token(host, policy)),
        )
    }

    /// Compute a unified content-and-dependency snapshot token covering the host drawing,
    /// all recursively resolved XREF file contents, unresolved/missing XREF entries, and
    /// the active XREF sandbox policy.
    ///
    /// Legacy v1 form over absolute paths: used only to accept cursors issued before
    /// `doc_id` v2, never reported.
    pub fn legacy_v1_token(
        &self,
        main_version: crate::cache_version::FileVersion,
        policy: &XrefSandboxPolicy,
    ) -> String {
        let timer = crate::cad_trace::identity_timer();
        let main_tok = main_version.token();
        if self.paths.is_empty() && self.versions.is_empty() {
            crate::cad_trace::add_identity_elapsed(timer);
            return main_tok;
        }
        let mut hasher = xxhash_rust::xxh3::Xxh3::new();
        hasher.update(b"cadpeek-scene-snap-v1:");
        hasher.update(main_tok.as_bytes());
        hasher.update(b"|policy:");
        hasher.update(format!("{policy:?}").as_bytes());

        let mut sorted_paths: Vec<(String, String, String)> = self
            .paths
            .iter()
            .map(|(parent, raw, resolved)| {
                (
                    parent.to_string_lossy().into_owned(),
                    raw.clone(),
                    resolved
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "<missing>".to_string()),
                )
            })
            .collect();
        sorted_paths.sort();
        for (parent, raw, res) in sorted_paths {
            hasher.update(b"|ref:");
            hasher.update(parent.as_bytes());
            hasher.update(b"=>");
            hasher.update(raw.as_bytes());
            hasher.update(b"=>");
            hasher.update(res.as_bytes());
        }

        let mut sorted_vers: Vec<(String, String)> = self
            .versions
            .iter()
            .map(|(p, v)| (p.to_string_lossy().into_owned(), v.token()))
            .collect();
        sorted_vers.sort();
        for (p, vtok) in sorted_vers {
            hasher.update(b"|ver:");
            hasher.update(p.as_bytes());
            hasher.update(b"=");
            hasher.update(vtok.as_bytes());
        }

        if self.incomplete {
            hasher.update(b"|incomplete=1");
        }
        let main_bytes = main_tok.rsplit('-').next().unwrap_or("0");
        let token = format!("{:032x}-{main_bytes}", hasher.digest128());
        crate::cad_trace::add_identity_elapsed(timer);
        token
    }

    pub fn estimated_bytes(&self) -> usize {
        self.paths.iter().map(|(p, r, t)| p.capacity() + r.capacity()
            + t.as_ref().map_or(0, PathBuf::capacity) + std::mem::size_of::<(PathBuf, String, Option<PathBuf>)>())
            .sum::<usize>() + self.versions.keys().map(PathBuf::capacity).sum::<usize>()
            + self.versions.capacity() * std::mem::size_of::<(PathBuf, crate::cache_version::FileVersion)>()
    }
}

// Only retained during the layout walk. A shared file can be reached through
// different ancestors, so a canonical file name alone cannot identify a cycle.
#[derive(Default)]
pub struct XrefFailures {
    skipped: Option<&'static str>,
    local: HashMap<String, &'static str>,
    children: HashMap<String, Self>,
}

impl XrefFailures {
    pub fn reason(&self, name: &str) -> Option<&'static str> {
        self.skipped.or_else(|| self.local.get(name).copied())
    }

    pub fn child(&self, name: &str) -> Option<&Self> {
        self.children.get(name)
    }

}

pub fn resolve_xrefs_tracked(
    doc: &CadDocument,
    parent_path: &Path,
    max_depth: usize,
    policy: &XrefSandboxPolicy,
    dependencies: Option<&mut XrefDependencies>,
    failures: Option<&mut XrefFailures>,
) -> Vec<ResolvedXref> {
    if max_depth == 0 || matches!(policy, XrefSandboxPolicy::Disabled) {
        if let Some(f) = failures {
            f.skipped = Some(if max_depth == 0 { "depth_limit" } else { "disabled" });
        }
        return Vec::new();
    }
    let mut active_stack = HashSet::new();
    if !parent_path.as_os_str().is_empty() {
        active_stack.insert(canonicalize_best_effort(parent_path));
    }
    let mut cache: HashMap<PathBuf, CachedXrefDoc> = HashMap::new();
    resolve_xrefs_inner(
        doc,
        parent_path,
        policy,
        0,
        max_depth,
        &mut active_stack,
        &mut cache,
        dependencies,
        failures,
    )
}

#[allow(clippy::too_many_arguments)]
fn resolve_xrefs_inner(
    doc: &CadDocument,
    parent_path: &Path,
    policy: &XrefSandboxPolicy,
    depth: usize,
    max_depth: usize,
    active_stack: &mut HashSet<PathBuf>,
    cache: &mut HashMap<PathBuf, CachedXrefDoc>,
    mut dependencies: Option<&mut XrefDependencies>,
    mut failures: Option<&mut XrefFailures>,
) -> Vec<ResolvedXref> {
    if depth >= max_depth {
        if let Some(f) = failures {
            f.skipped = Some("depth_limit");
        }
        return Vec::new();
    }

    let mut resolved_list = Vec::new();
    let host_layers = std::cell::LazyCell::new(|| build_layer_states(doc));
    for br in doc.block_records.iter() {
        if cad_kernel::request_ctx::request_cancelled() {
            break;
        }
        if !is_xref_block(br) {
            continue;
        }
        let mut record = |reason| {
            if let Some(f) = failures.as_deref_mut() {
                f.local.insert(br.name.to_ascii_lowercase(), reason);
            }
        };
        if br.xref_path.trim().is_empty() {
            record("empty_decoded_path");
            continue;
        }
        // AutoCAD protocol: Overlay XREFs are never loaded transitively at depth > 0.
        if depth > 0 && br.flags.is_xref_overlay {
            record("nested_overlay");
            continue;
        }
        let lookup = resolve_external_path_inner(&br.xref_path, parent_path, policy, is_allowed_xref_extension);
        let target = lookup.map(|p| canonicalize_best_effort(&p));
        if let Some(deps) = dependencies.as_deref_mut() {
            deps.paths.push((parent_path.to_owned(), br.xref_path.clone(), target.as_ref().ok().cloned()));
        }
        let canon = match target {
            Ok(canon) => canon,
            Err(reason) => {
                record(reason);
                crate::cad_trace!(
                    "xref.sandbox",
                    "block" => &br.name,
                    "raw_path" => &br.xref_path,
                    "found" => false,
                    "depth" => depth,
                    "is_overlay" => br.flags.is_xref_overlay
                );
                continue;
            }
        };
        if active_stack.contains(&canon) {
            record("cycle");
            continue;
        }

        let cached = if let Some(hit) = cache.get(&canon) {
            hit.clone()
        } else {
            if let Some(deps) = dependencies.as_deref_mut() {
                let _child = crate::cad_trace::child_read_scope();
                match crate::cache_version::FileVersion::read(&canon, None) {
                    Ok(version) => { deps.versions.insert(canon.clone(), version); }
                    Err(_) => deps.incomplete = true,
                }
            }
            crate::cad_trace::count_identity(crate::cad_trace::IdentityCounter::ChildParses, 1);
            let Ok((child_doc, _probe)) = load_cad_doc(&canon) else {
                record("load_failed");
                if let Some(deps) = dependencies.as_deref_mut() {
                    deps.incomplete = true;
                }
                continue;
            };
            let child_ctx = DocDecodeCtx::from_doc(&child_doc, Some(&canon));
            let entry = CachedXrefDoc {
                layer_states: build_layer_states(&child_doc),
                text_styles: build_text_style_map(&child_doc),
                doc: Arc::new(child_doc),
                decode_ctx: child_ctx,
            };
            cache.insert(canon.clone(), entry.clone());
            entry
        };

        active_stack.insert(canon.clone());
        let mut child_failures = failures.as_ref().map(|_| XrefFailures::default());
        let children = resolve_xrefs_inner(
            &cached.doc,
            &canon,
            policy,
            depth + 1,
            max_depth,
            active_stack,
            cache,
            dependencies.as_deref_mut(),
            child_failures.as_mut(),
        );
        active_stack.remove(&canon);
        if let (Some(parent), Some(child)) = (failures.as_deref_mut(), child_failures) {
            if child.skipped.is_some() || !child.local.is_empty() || !child.children.is_empty() {
                parent.children.insert(br.name.to_ascii_lowercase(), child);
            }
        }

        // Apply host overrides per attachment, leaving the cached source reusable.
        let mut layer_states = cached.layer_states;
        let prefix = format!("{}|", br.name.to_ascii_lowercase());
        for (name, state) in host_layers.iter() {
            if let Some(child) = name.strip_prefix(&prefix) {
                layer_states.insert(child.to_string(), state.clone());
            }
        }
        resolved_list.push(ResolvedXref {
            block_name: br.name.clone(),
            raw_xref_path: br.xref_path.clone(),
            resolved_path: canon,
            is_overlay: br.flags.is_xref_overlay,
            doc: cached.doc,
            decode_ctx: cached.decode_ctx,
            layer_states,
            text_styles: cached.text_styles,
            children,
        });
    }

    resolved_list
}

// ============================================================================
// 2. 3D MESH / POLYFACE / POLYGONMESH / 3DFACE 2D Wireframe Projection
// ============================================================================

pub type WireframeSegment = ((f64, f64), (f64, f64));

struct WireframeEdgeCollector<'a> {
    world: Option<&'a Mat4>,
    seen: HashSet<((i64, i64), (i64, i64))>,
    edges: Vec<WireframeSegment>,
    max_edges: usize,
}

impl<'a> WireframeEdgeCollector<'a> {
    fn new(max_edges: usize, world: Option<&'a Mat4>) -> Self {
        Self {
            world,
            seen: HashSet::new(),
            edges: Vec::new(),
            max_edges,
        }
    }

    #[inline]
    fn is_full(&self) -> bool {
        self.edges.len() >= self.max_edges
    }

    #[inline]
    fn quantize(x: f64, y: f64) -> Option<(i64, i64)> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        const SCALE: f64 = 1_000_000.0;
        const BOUND: f64 = (i64::MAX / 2) as f64;
        let qx = (x * SCALE).round().clamp(-BOUND, BOUND) as i64;
        let qy = (y * SCALE).round().clamp(-BOUND, BOUND) as i64;
        Some((qx, qy))
    }

    fn push_edge(&mut self, a: Vector3, b: Vector3) {
        if self.is_full() {
            return;
        }
        // A Z-only edge can have nonzero XY extent through a tilted INSERT.
        // Project before comparing endpoints in that case, not after.
        let (a, b) = if let Some(world) = self.world {
            (world.transform_vector(a), world.transform_vector(b))
        } else {
            (a, b)
        };
        let Some(ka) = Self::quantize(a.x, a.y) else {
            return;
        };
        let Some(kb) = Self::quantize(b.x, b.y) else {
            return;
        };
        if ka == kb {
            return;
        }
        let key = if ka <= kb { (ka, kb) } else { (kb, ka) };
        if self.seen.insert(key) {
            self.edges.push(((a.x, a.y), (b.x, b.y)));
        }
    }
}

/// Project a 3D mesh/face entity (`Mesh`, `PolyfaceMesh`, `PolygonMesh`, `Face3D`)
/// into deduplicated 2D `(x, y)` wireframe segments, capped at `MAX_MESH_WIREFRAME_EDGES` (200,000).
pub fn collect_mesh_wireframe_edges(entity: &EntityType) -> Vec<WireframeSegment> {
    collect_mesh_wireframe_edges_capped(entity, MAX_MESH_WIREFRAME_EDGES)
}

/// Same as [`collect_mesh_wireframe_edges`] with an explicit edge cap.
pub fn collect_mesh_wireframe_edges_capped(
    entity: &EntityType,
    max_edges: usize,
) -> Vec<WireframeSegment> {
    collect_mesh_wireframe_edges_with_projection(entity, max_edges, None)
}

pub fn mesh_projection_uses_z(world: &Mat4) -> bool {
    world.projects_z()
}

/// Keep the historical local deduplication for planar transforms.
pub fn project_mesh_wireframe_edges(
    entity: &EntityType,
    world: &Mat4,
) -> Vec<WireframeSegment> {
    if !mesh_projection_uses_z(world) {
        let mut edges = collect_mesh_wireframe_edges(entity);
        for (a, b) in &mut edges {
            *a = world.apply_xy(a.0, a.1);
            *b = world.apply_xy(b.0, b.1);
        }
        return edges;
    }
    // Translation does not affect which projected endpoints coincide.
    let (tx, ty) = world.apply_xy(0.0, 0.0);
    let mut edges = collect_mesh_wireframe_edges_with_projection(
        entity, MAX_MESH_WIREFRAME_EDGES, Some(world),
    );
    for (a, b) in &mut edges {
        a.0 += tx;
        a.1 += ty;
        b.0 += tx;
        b.1 += ty;
    }
    edges
}

fn collect_mesh_wireframe_edges_with_projection(
    entity: &EntityType,
    max_edges: usize,
    world: Option<&Mat4>,
) -> Vec<WireframeSegment> {
    if max_edges == 0 {
        return Vec::new();
    }
    let mut collector = WireframeEdgeCollector::new(max_edges, world);
    match entity {
        EntityType::Face3D(face) => {
            for (a, b) in cad_kernel::entity_geom::solid_mask::extract_face3d_visible_edges(face) {
                collector.push_edge(a, b);
            }
        }
        EntityType::PolyfaceMesh(mesh) => {
            let vlen = mesh.vertices.len();
            for face in &mesh.faces {
                if collector.is_full() {
                    break;
                }
                let raw = [
                    face.index1,
                    face.index2,
                    face.index3,
                    if face.is_quad() { face.index4 } else { 0 },
                ];
                let active: Vec<i16> = raw.into_iter().filter(|&idx| idx != 0).collect();
                let count = active.len();
                if count < 2 {
                    continue;
                }
                for i in 0..count {
                    let start_raw = active[i];
                    if start_raw < 0 {
                        // Negative index marks the edge starting at this vertex as invisible.
                        continue;
                    }
                    let end_raw = active[(i + 1) % count];
                    let s_idx = start_raw.unsigned_abs() as usize;
                    let e_idx = end_raw.unsigned_abs() as usize;
                    if s_idx >= 1 && s_idx <= vlen && e_idx >= 1 && e_idx <= vlen {
                        collector.push_edge(
                            mesh.vertices[s_idx - 1].location,
                            mesh.vertices[e_idx - 1].location,
                        );
                    }
                }
            }
        }
        EntityType::PolygonMesh(mesh) => {
            let m = mesh.m_vertex_count.max(0) as usize;
            let n = mesh.n_vertex_count.max(0) as usize;
            if m > 0 && n > 0 {
                let closed_m = mesh.is_closed_m() && m >= 2;
                let closed_n = mesh.is_closed_n() && n >= 2;
                let n_edges = if closed_n { n } else { n.saturating_sub(1) };
                let m_edges = if closed_m { m } else { m.saturating_sub(1) };

                // Edges along N direction (within each M row)
                for r in 0..m {
                    if collector.is_full() {
                        break;
                    }
                    for c in 0..n_edges {
                        let next_c = (c + 1) % n;
                        if let (Some(a), Some(b)) =
                            (mesh.vertices.get(r * n + c), mesh.vertices.get(r * n + next_c))
                        {
                            collector.push_edge(a.location, b.location);
                        }
                    }
                }

                // Edges along M direction (within each N column)
                for r in 0..m_edges {
                    if collector.is_full() {
                        break;
                    }
                    let next_r = (r + 1) % m;
                    for c in 0..n {
                        if let (Some(a), Some(b)) =
                            (mesh.vertices.get(r * n + c), mesh.vertices.get(next_r * n + c))
                        {
                            collector.push_edge(a.location, b.location);
                        }
                    }
                }
            }
        }
        EntityType::Mesh(mesh) => {
            let vlen = mesh.vertices.len();
            for edge in &mesh.edges {
                if collector.is_full() {
                    break;
                }
                if edge.start < vlen && edge.end < vlen {
                    collector.push_edge(mesh.vertices[edge.start], mesh.vertices[edge.end]);
                }
            }
            for face in &mesh.faces {
                if collector.is_full() {
                    break;
                }
                let k = face.vertices.len();
                if k < 2 {
                    continue;
                }
                for i in 0..k {
                    let s = face.vertices[i];
                    let e = face.vertices[(i + 1) % k];
                    if s < vlen && e < vlen {
                        collector.push_edge(mesh.vertices[s], mesh.vertices[e]);
                    }
                }
            }
        }
        _ => {}
    }
    collector.edges
}

// ============================================================================
// 3. Proxy Entity (ACAD_PROXY_ENTITY / Extended / Unknown) Fallback Extractor
// ============================================================================

/// Extracted 2D geometry, text, and fallback placeholder info for a proxy/extended/unknown entity.
#[derive(Debug, Clone, PartialEq)]
pub struct ProxyFallback {
    pub class_name: String,
    pub polylines: Vec<Vec<(f64, f64)>>,
    /// `(x, y, height, text)`
    pub texts: Vec<(f64, f64, f64, String)>,
    pub bounds: Option<((f64, f64), (f64, f64))>,
    pub is_placeholder: bool,
    pub placeholder_label: Option<String>,
}

/// Borrow a complete byte-aligned record. Keep acadrust's ordering and
/// bit handling for split, padded, sparse or unaligned data.
pub fn proxy_bytes(payload: &acadrust::objects::ProxyPayload) -> std::borrow::Cow<'_, [u8]> {
    if let [record] = payload.records.as_slice() {
        if record.bit_offset == 0 && record.bit_count == payload.bit_count
            && record.data.len().checked_mul(8) == Some(payload.bit_count as usize)
        {
            return std::borrow::Cow::Borrowed(&record.data);
        }
    }
    std::borrow::Cow::Owned(payload.data())
}

/// Extract 2D geometry and text from `EntityType::Extended` (including `ACAD_PROXY_ENTITY`
/// AcGi proxy graphics streams and structured extended variants) and `EntityType::Unknown`.
///
/// Returns `None` for standard non-proxy/non-extended entities.
#[cfg(test)]
pub fn extract_proxy_fallback(e: &EntityType) -> Option<ProxyFallback> {
    extract_proxy_fallback_with_ctx(e, &DocDecodeCtx::default_western())
}

/// Extract geometry, texts, and bounds from `ACAD_PROXY_ENTITY` / `Extended` / `Unknown`
/// using an explicit `DocDecodeCtx` for codepage-faithful legacy text decoding.
pub fn extract_proxy_fallback_with_ctx(
    e: &EntityType,
    ctx: &DocDecodeCtx,
) -> Option<ProxyFallback> {
    let class_name = match e {
        EntityType::Extended(ext) => match &ext.data {
            ExtendedEntityData::Proxy(p) if !p.dxf_subclass.trim().is_empty() => {
                p.dxf_subclass.trim().to_string()
            }
            ExtendedEntityData::RegisteredClass(r) if !r.dxf_name.trim().is_empty() => {
                r.dxf_name.trim().to_string()
            }
            ExtendedEntityData::RegisteredClass(r) if !r.cpp_class_name.trim().is_empty() => {
                r.cpp_class_name.trim().to_string()
            }
            _ => ext.class_name().to_string(),
        },
        EntityType::Unknown(u) => {
            if u.dxf_name.trim().is_empty() {
                "UNKNOWN".to_string()
            } else {
                u.dxf_name.trim().to_string()
            }
        }
        _ => return None,
    };

    let mut polylines: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut texts: Vec<(f64, f64, f64, String)> = Vec::new();
    let mut bounds: Option<((f64, f64), (f64, f64))> = None;

    // 1. Decode AcGi binary proxy graphics directly via `acadrust::entities::proxy_graphics::CheckedProxyGraphics`.
    if let EntityType::Extended(ext) = e {
        if let ExtendedEntityData::Proxy(proxy) = &ext.data {
            let proxy_bytes = proxy_bytes(&proxy.graphics);
            if !proxy_bytes.is_empty() {
                parse_acgi_proxy_stream_with_ctx(&proxy_bytes, ctx, &mut polylines, &mut texts, &mut bounds);
            }
        }
    }
    if polylines.is_empty() && texts.is_empty() {
        if let Some(raw_graphics) = e.common().graphic_data.as_deref() {
            if !raw_graphics.is_empty() {
                parse_acgi_proxy_stream_with_ctx(raw_graphics, ctx, &mut polylines, &mut texts, &mut bounds);
            }
        }
    }

    // 2. Fallback to structured ExtendedEntityData fields or raw DXF group codes.
    match e {
        EntityType::Extended(ext) => match &ext.data {
            other if other.toolset_record().is_some() => {
                if let Some((_, arch)) = other.toolset_record() {
                    if polylines.is_empty() {
                        for prof in &arch.profiles {
                            let pts: Vec<(f64, f64)> = prof
                                .iter()
                                .filter(|v| v.x.is_finite() && v.y.is_finite())
                                .map(|v| (v.x, v.y))
                                .collect();
                            if pts.len() >= 2 {
                                polylines.push(pts);
                            }
                        }
                    }
                }
            }
            ExtendedEntityData::SectionObject(sec) => {
                for loop_pts in [&sec.vertices, &sec.back_line_vertices] {
                    let pts: Vec<(f64, f64)> = loop_pts
                        .iter()
                        .filter(|v| v.x.is_finite() && v.y.is_finite())
                        .map(|v| (v.x, v.y))
                        .collect();
                    if pts.len() >= 2 {
                        polylines.push(pts);
                    }
                }
            }
            ExtendedEntityData::RemoteText(rt) => {
                if rt.position.x.is_finite() && rt.position.y.is_finite() && !rt.text.is_empty() {
                    let h = if rt.height.is_finite() { rt.height.abs() } else { 0.0 };
                    texts.push((rt.position.x, rt.position.y, h, rt.text.clone()));
                }
            }
            ExtendedEntityData::ArcAlignedText(at) => {
                if at.center.x.is_finite() && at.center.y.is_finite() && !at.text.is_empty() {
                    let h = if at.text_size.is_finite() { at.text_size.abs() } else { 0.0 };
                    texts.push((at.center.x, at.center.y, h, at.text.clone()));
                }
            }
            ExtendedEntityData::GeoPositionMarker(gm) => {
                if gm.position.x.is_finite() && gm.position.y.is_finite() {
                    if let Some(m) = &gm.embedded_mtext {
                        if !m.value.trim().is_empty() {
                            let h = if m.height.is_finite() { m.height.abs() } else { 0.0 };
                            texts.push((m.insertion_point.x, m.insertion_point.y, h, m.value.clone()));
                        }
                    } else if !gm.notes.trim().is_empty() {
                        texts.push((gm.position.x, gm.position.y, 0.0, gm.notes.clone()));
                    }
                }
            }
            ExtendedEntityData::PointCloud(pc) => {
                extend_bounds_point(&mut bounds, pc.extents_min.x, pc.extents_min.y);
                extend_bounds_point(&mut bounds, pc.extents_max.x, pc.extents_max.y);
            }
            ExtendedEntityData::PointCloudEx(pc) => {
                extend_bounds_point(&mut bounds, pc.extents_min.x, pc.extents_min.y);
                extend_bounds_point(&mut bounds, pc.extents_max.x, pc.extents_max.y);
            }
            ExtendedEntityData::Proxy(proxy) => {
                if polylines.is_empty() && texts.is_empty() && !proxy.dxf_data.is_empty() {
                    extract_from_dxf_codes(&proxy.dxf_data, ctx, &mut polylines, &mut texts, &mut bounds);
                }
            }
            _ => {}
        },
        EntityType::Unknown(u) => {
            if polylines.is_empty() && texts.is_empty() {
                if let Some(codes) = u.raw_dxf_codes.as_deref() {
                    extract_from_dxf_codes(codes, ctx, &mut polylines, &mut texts, &mut bounds);
                }
            }
        }
        _ => {}
    }

    // Recompute/expand bounds from extracted geometry when present.
    for poly in &polylines {
        for &(x, y) in poly {
            extend_bounds_point(&mut bounds, x, y);
        }
    }
    for &(x, y, _, _) in &texts {
        extend_bounds_point(&mut bounds, x, y);
    }

    // Fallback to entity bounding_box() only when non-degenerate and finite.
    if bounds.is_none() {
        let bb = e.as_entity().bounding_box();
        if bb.min.x.is_finite()
            && bb.min.y.is_finite()
            && bb.max.x.is_finite()
            && bb.max.y.is_finite()
            && ((bb.max.x - bb.min.x).abs() > 1e-9 || (bb.max.y - bb.min.y).abs() > 1e-9)
        {
            bounds = Some(((bb.min.x, bb.min.y), (bb.max.x, bb.max.y)));
        }
    }

    // If no geometry or text was recovered, emit an honest labeled bounding box placeholder.
    if polylines.is_empty() && texts.is_empty() {
        let label = format!("[PROXY: {}]", class_name);
        if let Some(((min_x, min_y), (max_x, max_y))) = bounds {
            polylines.push(vec![
                (min_x, min_y),
                (max_x, min_y),
                (max_x, max_y),
                (min_x, max_y),
                (min_x, min_y),
            ]);
            let cx = 0.5 * (min_x + max_x);
            let cy = 0.5 * (min_y + max_y);
            let span_h = (max_y - min_y).abs();
            let span_w = (max_x - min_x).abs();
            let h = if span_h > 1e-12 {
                span_h * 0.15
            } else if span_w > 1e-12 {
                span_w * 0.08
            } else {
                0.0
            };
            texts.push((cx, cy, h, label.clone()));
        }
        return Some(ProxyFallback {
            class_name,
            polylines,
            texts,
            bounds,
            is_placeholder: true,
            placeholder_label: Some(label),
        });
    }

    Some(ProxyFallback {
        class_name,
        polylines,
        texts,
        bounds,
        is_placeholder: false,
        placeholder_label: None,
    })
}

fn extend_bounds_point(bounds: &mut Option<((f64, f64), (f64, f64))>, x: f64, y: f64) {
    if !x.is_finite() || !y.is_finite() {
        return;
    }
    match bounds {
        Some(((min_x, min_y), (max_x, max_y))) => {
            *min_x = min_x.min(x);
            *min_y = min_y.min(y);
            *max_x = max_x.max(x);
            *max_y = max_y.max(y);
        }
        None => {
            *bounds = Some(((x, y), (x, y)));
        }
    }
}

fn extract_from_dxf_codes(
    codes: &[(i32, String)],
    ctx: &DocDecodeCtx,
    polylines: &mut Vec<Vec<(f64, f64)>>,
    texts: &mut Vec<(f64, f64, f64, String)>,
    bounds: &mut Option<((f64, f64), (f64, f64))>,
) {
    // Check for inline hex proxy graphics (group 310) if not already decoded into ProxyPayload.
    let mut hex_bytes = Some(Vec::new());
    let mut primary_pts: Vec<(f64, f64)> = Vec::new();
    let mut secondary_pts: Vec<(f64, f64)> = Vec::new();
    let mut cur_x10: Option<f64> = None;
    let mut cur_x11: Option<f64> = None;
    let mut pending_text: Option<String> = None;
    let mut text_height: Option<f64> = None;

    for (code, val) in codes {
        match *code {
            310 => {
                if let Some(bytes) = hex_bytes.as_mut() {
                    let chunk = val.trim().as_bytes();
                    let offset = bytes.len();
                    bytes.resize(offset + chunk.len() / 2, 0);
                    // A damaged chunk invalidates offsets throughout the binary stream.
                    if hex::decode_to_slice(chunk, &mut bytes[offset..]).is_err() {
                        crate::cad_trace!("proxy.invalid_graphics", "reason"=>"invalid_hex_chunk");
                        hex_bytes = None;
                    }
                }
            }
            10 => cur_x10 = val.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
            20 => {
                if let (Some(x), Ok(y)) = (cur_x10.take(), val.trim().parse::<f64>()) {
                    if y.is_finite() {
                        primary_pts.push((x, y));
                        extend_bounds_point(bounds, x, y);
                    }
                }
            }
            11 => cur_x11 = val.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
            21 => {
                if let (Some(x), Ok(y)) = (cur_x11.take(), val.trim().parse::<f64>()) {
                    if y.is_finite() {
                        secondary_pts.push((x, y));
                        extend_bounds_point(bounds, x, y);
                    }
                }
            }
            40 => {
                if let Ok(h) = val.trim().parse::<f64>() {
                    if h.is_finite() && h > 0.0 {
                        text_height = Some(h);
                    }
                }
            }
            1 | 300 | 302 => {
                let t = val.trim();
                if !t.is_empty() && pending_text.is_none() {
                    pending_text = Some(t.to_string());
                }
            }
            _ => {}
        }
    }

    if let Some(hex_bytes) = hex_bytes.filter(|b| !b.is_empty()) {
        parse_acgi_proxy_stream_with_ctx(&hex_bytes, ctx, polylines, texts, bounds);
        if !polylines.is_empty() || !texts.is_empty() {
            return;
        }
    }

    if let Some(txt) = pending_text {
        if let Some(&(x, y)) = primary_pts.first().or_else(|| secondary_pts.first()) {
            let eff_h = text_height.unwrap_or_else(|| {
                bounds
                    .map(|((x0, y0), (x1, y1))| (y1 - y0).abs().max((x1 - x0).abs()) * 0.15)
                    .filter(|&v| v.is_finite() && v > 1e-12)
                    .unwrap_or(0.0)
            });
            texts.push((x, y, eff_h, txt));
        }
    }
    if primary_pts.len() >= 2 {
        polylines.push(primary_pts);
    } else if primary_pts.len() == 1 && !secondary_pts.is_empty() {
        polylines.push(vec![primary_pts[0], secondary_pts[0]]);
    }
}

// ----------------------------------------------------------------------------
// Binary AcGi Proxy Graphics Metafile Stream Parser
// ----------------------------------------------------------------------------

fn arbitrary_axis_basis(normal: Vector3) -> (Vector3, Vector3) {
    let n = if normal.length_squared() > 1e-18 {
        normal
    } else {
        Vector3::UNIT_Z
    };
    let m = acadrust::types::Matrix3::arbitrary_axis(n).m;
    (
        Vector3::new(m[0][0], m[1][0], m[2][0]),
        Vector3::new(m[0][1], m[1][1], m[2][1]),
    )
}

fn apply_xform_stack(stack: &[[f64; 16]], p: Vector3) -> (f64, f64) {
    let mut cur = p;
    for m in stack.iter().rev() {
        let nx = m[0] * cur.x + m[1] * cur.y + m[2] * cur.z + m[3];
        let ny = m[4] * cur.x + m[5] * cur.y + m[6] * cur.z + m[7];
        let nz = m[8] * cur.x + m[9] * cur.y + m[10] * cur.z + m[11];
        if nx.is_finite() && ny.is_finite() && nz.is_finite() {
            cur = Vector3::new(nx, ny, nz);
        }
    }
    (cur.x, cur.y)
}

fn tessellate_circle_pts(
    center: Vector3,
    radius: f64,
    normal: Vector3,
    stack: &[[f64; 16]],
) -> Option<Vec<(f64, f64)>> {
    if !radius.is_finite() || radius.abs() <= 1e-12 {
        return None;
    }
    let (u, v) = arbitrary_axis_basis(normal);
    let r = radius.abs();
    const SEGS: usize = 32;
    let mut pts = Vec::with_capacity(SEGS + 1);
    for i in 0..=SEGS {
        let a = (i as f64 / SEGS as f64) * TAU;
        let p = Vector3::new(
            center.x + (u.x * a.cos() + v.x * a.sin()) * r,
            center.y + (u.y * a.cos() + v.y * a.sin()) * r,
            center.z + (u.z * a.cos() + v.z * a.sin()) * r,
        );
        pts.push(apply_xform_stack(stack, p));
    }
    Some(pts)
}

fn circle_from_three_points(p1: Vector3, p2: Vector3, p3: Vector3) -> Option<(Vector3, f64, Vector3)> {
    let a = Vector3::new(p2.x - p1.x, p2.y - p1.y, p2.z - p1.z);
    let b = Vector3::new(p3.x - p1.x, p3.y - p1.y, p3.z - p1.z);
    let cross = a.cross(&b);
    let cross_sq = cross.length_squared();
    if cross_sq <= 1e-18 {
        return None;
    }
    let a_sq = a.length_squared();
    let b_sq = b.length_squared();
    let term1 = cross.cross(&a) * b_sq;
    let term2 = b.cross(&cross) * a_sq;
    let denom = 2.0 * cross_sq;
    let offset = Vector3::new(
        (term1.x + term2.x) / denom,
        (term1.y + term2.y) / denom,
        (term1.z + term2.z) / denom,
    );
    let center = Vector3::new(p1.x + offset.x, p1.y + offset.y, p1.z + offset.z);
    let radius = offset.length();
    Some((center, radius, cross.normalize()))
}

fn tessellate_arc_pts(
    center: Vector3,
    radius: f64,
    normal: Vector3,
    start_dir: Vector3,
    sweep_angle: f64,
    arc_type: i32,
    stack: &[[f64; 16]],
) -> Option<Vec<(f64, f64)>> {
    if !radius.is_finite() || radius.abs() <= 1e-12 || !sweep_angle.is_finite() {
        return None;
    }
    let n = if normal.length_squared() > 1e-18 {
        normal.normalize()
    } else {
        Vector3::UNIT_Z
    };
    let u = if start_dir.length_squared() > 1e-18 {
        start_dir.normalize()
    } else {
        arbitrary_axis_basis(n).0
    };
    let v = n.cross(&u).normalize();
    let r = radius.abs();
    let segs = ((sweep_angle.abs() / TAU) * 32.0).ceil().clamp(4.0, 64.0) as usize;
    let mut pts = Vec::with_capacity(segs + 3);
    if arc_type == 2 {
        // Pie sector
        pts.push(apply_xform_stack(stack, center));
    }
    for i in 0..=segs {
        let a = (i as f64 / segs as f64) * sweep_angle;
        let p = Vector3::new(
            center.x + (u.x * a.cos() + v.x * a.sin()) * r,
            center.y + (u.y * a.cos() + v.y * a.sin()) * r,
            center.z + (u.z * a.cos() + v.z * a.sin()) * r,
        );
        pts.push(apply_xform_stack(stack, p));
    }
    if (arc_type == 1 || arc_type == 2) && !pts.is_empty() {
        pts.push(pts[0]);
    }
    Some(pts)
}

/// Decode an AutoCAD AcGi proxy graphics metafile stream via `acadrust::entities::proxy_graphics::CheckedProxyGraphics`
/// using an explicit `DocDecodeCtx` (zero manual binary stream parser, zero hardcoded `GB18030`).
pub fn parse_acgi_proxy_stream_with_ctx(
    data: &[u8],
    ctx: &DocDecodeCtx,
    polylines: &mut Vec<Vec<(f64, f64)>>,
    texts: &mut Vec<(f64, f64, f64, String)>,
    bounds: &mut Option<((f64, f64), (f64, f64))>,
) -> bool {
    let Ok(checked) = CheckedProxyGraphics::decode_checked(data) else {
        return false;
    };
    let mut xform_stack: Vec<[f64; 16]> = Vec::new();
    let parsed_any = !checked.records.is_empty();

    for rec in checked.records {
        match rec {
            CheckedProxyGraphicRecord::UnicodeText(ut) => {
                if !ut.text.trim().is_empty() && ut.height.is_finite() {
                    let (px, py) = apply_xform_stack(&xform_stack, ut.position);
                    texts.push((px, py, ut.height.abs(), ut.text));
                }
            }
            CheckedProxyGraphicRecord::Command(cmd) => match cmd {
                ProxyGraphicCommand::Extents([min_p, max_p]) => {
                    let (ax, ay) = apply_xform_stack(&xform_stack, min_p);
                    let (bx, by) = apply_xform_stack(&xform_stack, max_p);
                    extend_bounds_point(bounds, ax, ay);
                    extend_bounds_point(bounds, bx, by);
                }
                ProxyGraphicCommand::Circle {
                    center,
                    radius,
                    normal,
                } => {
                    if let Some(pts) = tessellate_circle_pts(center, radius, normal, &xform_stack) {
                        polylines.push(pts);
                    }
                }
                ProxyGraphicCommand::Circle3([p1, p2, p3]) => {
                    if let Some((center, radius, normal)) = circle_from_three_points(p1, p2, p3) {
                        if let Some(pts) =
                            tessellate_circle_pts(center, radius, normal, &xform_stack)
                        {
                            polylines.push(pts);
                        }
                    } else {
                        polylines.push(vec![
                            apply_xform_stack(&xform_stack, p1),
                            apply_xform_stack(&xform_stack, p2),
                            apply_xform_stack(&xform_stack, p3),
                        ]);
                    }
                }
                ProxyGraphicCommand::CircularArc {
                    center,
                    radius,
                    normal,
                    start_direction,
                    sweep_angle,
                    arc_type,
                } => {
                    if let Some(pts) = tessellate_arc_pts(
                        center,
                        radius,
                        normal,
                        start_direction,
                        sweep_angle,
                        arc_type,
                        &xform_stack,
                    ) {
                        polylines.push(pts);
                    }
                }
                ProxyGraphicCommand::CircularArc3 {
                    points: [p1, p2, p3],
                    arc_type,
                } => {
                    if let Some((center, radius, normal)) = circle_from_three_points(p1, p2, p3) {
                        let u = (p1 - center).normalize();
                        let v = normal.cross(&u).normalize();
                        let mid = p2 - center;
                        let end = p3 - center;
                        let a_mid = (mid.x * v.x + mid.y * v.y + mid.z * v.z)
                            .atan2(mid.x * u.x + mid.y * u.y + mid.z * u.z)
                            .rem_euclid(TAU);
                        let a_end = (end.x * v.x + end.y * v.y + end.z * v.z)
                            .atan2(end.x * u.x + end.y * u.y + end.z * u.z)
                            .rem_euclid(TAU);
                        let sweep = if a_mid <= a_end { a_end } else { a_end - TAU };
                        if let Some(pts) = tessellate_arc_pts(
                            center,
                            radius,
                            normal,
                            u,
                            sweep,
                            arc_type,
                            &xform_stack,
                        ) {
                            polylines.push(pts);
                        }
                    } else {
                        polylines.push(vec![
                            apply_xform_stack(&xform_stack, p1),
                            apply_xform_stack(&xform_stack, p2),
                            apply_xform_stack(&xform_stack, p3),
                        ]);
                    }
                }
                ProxyGraphicCommand::Polyline(verts)
                | ProxyGraphicCommand::PolylineWithNormal {
                    vertices: verts, ..
                } => {
                    let pts: Vec<(f64, f64)> = verts
                        .into_iter()
                        .map(|v| apply_xform_stack(&xform_stack, v))
                        .collect();
                    if pts.len() >= 2 {
                        polylines.push(pts);
                    }
                }
                ProxyGraphicCommand::Polygon(verts) => {
                    let mut pts: Vec<(f64, f64)> = verts
                        .into_iter()
                        .map(|v| apply_xform_stack(&xform_stack, v))
                        .collect();
                    if pts.len() >= 2 {
                        if pts.first() != pts.last() {
                            pts.push(pts[0]);
                        }
                        polylines.push(pts);
                    }
                }
                ProxyGraphicCommand::StyledUnicodeText(st) => {
                    if !st.text.trim().is_empty() && st.height.is_finite() {
                        let (px, py) = apply_xform_stack(&xform_stack, st.position);
                        texts.push((px, py, st.height.abs(), st.text));
                    }
                }
                ProxyGraphicCommand::LegacyText(lt) => {
                    let decoded = ctx.decode_legacy_bytes(&lt.text);
                    if !decoded.trim().is_empty() && lt.height.is_finite() {
                        let (px, py) = apply_xform_stack(&xform_stack, lt.position);
                        texts.push((px, py, lt.height.abs(), decoded));
                    }
                }
                ProxyGraphicCommand::PushTransform(m) => {
                    if xform_stack.len() < 32 {
                        xform_stack.push(m);
                    }
                }
                ProxyGraphicCommand::PopTransform => {
                    let _ = xform_stack.pop();
                }
                ProxyGraphicCommand::Mesh {
                    rows,
                    columns,
                    vertices,
                    ..
                } => {
                    let r = rows as usize;
                    let c = columns as usize;
                    if r > 0
                        && c > 0
                        && r.checked_mul(c).is_some_and(|tot| tot <= vertices.len() && tot <= 100_000)
                    {
                        let grid: Vec<(f64, f64)> = vertices
                            .into_iter()
                            .take(r * c)
                            .map(|v| apply_xform_stack(&xform_stack, v))
                            .collect();
                        if c >= 2 {
                            for ri in 0..r {
                                polylines.push(grid[ri * c..(ri + 1) * c].to_vec());
                            }
                        }
                        if r >= 2 {
                            for ci in 0..c {
                                polylines.push((0..r).map(|ri| grid[ri * c + ci]).collect());
                            }
                        }
                    }
                }
                ProxyGraphicCommand::Shell {
                    vertices,
                    face_list,
                    ..
                } => {
                    if !vertices.is_empty() && vertices.len() <= 200_000 && face_list.len() <= 500_000
                    {
                        let verts: Vec<(f64, f64)> = vertices
                            .into_iter()
                            .map(|v| apply_xform_stack(&xform_stack, v))
                            .collect();
                        let mut idx = 0usize;
                        while idx < face_list.len() {
                            let cnt = face_list[idx].unsigned_abs() as usize;
                            idx += 1;
                            if cnt < 2 || idx + cnt > face_list.len() {
                                break;
                            }
                            let mut loop_pts = Vec::with_capacity(cnt + 1);
                            for &vi in &face_list[idx..idx + cnt] {
                                if vi >= 0 && (vi as usize) < verts.len() {
                                    loop_pts.push(verts[vi as usize]);
                                }
                            }
                            idx += cnt;
                            if loop_pts.len() >= 2 {
                                loop_pts.push(loop_pts[0]);
                                polylines.push(loop_pts);
                            }
                        }
                    }
                }
                ProxyGraphicCommand::LwPolyline(lp) => {
                    if lp.points.len() >= 2 {
                        let elev = lp.elevation.unwrap_or(0.0);
                        let normal = lp.extrusion.unwrap_or(Vector3::UNIT_Z);
                        let mut pts: Vec<(f64, f64)> = lp
                            .points
                            .iter()
                            .map(|&[x, y]| {
                                let (wx, wy) = crate::transform::ocs_to_wcs_2d(normal, x, y, elev);
                                apply_xform_stack(&xform_stack, Vector3::new(wx, wy, 0.0))
                            })
                            .collect();
                        if (lp.flags & 512) != 0 && pts.first() != pts.last() {
                            pts.push(pts[0]);
                        }
                        if pts.len() >= 2 {
                            polylines.push(pts);
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    parsed_any
}

/// Backward-compatible wrapper using default Western context (tests only).
#[cfg(test)]
pub fn parse_acgi_proxy_stream(
    data: &[u8],
    polylines: &mut Vec<Vec<(f64, f64)>>,
    texts: &mut Vec<(f64, f64, f64, String)>,
    bounds: &mut Option<((f64, f64), (f64, f64))>,
) -> bool {
    parse_acgi_proxy_stream_with_ctx(
        data,
        &DocDecodeCtx::default_western(),
        polylines,
        texts,
        bounds,
    )
}

// ============================================================================
// 4. Chunked Unlimited Polyline Stroke Helper
// ============================================================================

/// Split an arbitrary-length polyline into overlapping chunks of at most `chunk_size`
/// vertices (defaulting to `DEFAULT_POLYLINE_CHUNK_SIZE = 4096` when `chunk_size == 0`),
/// repeating `pts[end - 1]` as the next chunk's start so strokes remain continuous.
///
/// When `pts.len() <= effective_chunk`, invokes `f(pts, closed)` directly once.
/// When split and `closed == true`, invokes `f(&[pts[last], pts[0]], false)` at the end
/// so the closing segment is never dropped.
pub fn for_each_polyline_chunk<T: Copy, F>(
    pts: &[T],
    closed: bool,
    chunk_size: usize,
    mut f: F,
) where
    F: FnMut(&[T], bool),
{
    if pts.len() < 2 {
        return;
    }
    let limit = if chunk_size == 0 {
        DEFAULT_POLYLINE_CHUNK_SIZE
    } else {
        chunk_size.max(2)
    };

    if pts.len() <= limit {
        f(pts, closed);
        return;
    }

    let mut start = 0usize;
    while start + 1 < pts.len() {
        let end = (start + limit).min(pts.len());
        f(&pts[start..end], false);
        if end == pts.len() {
            break;
        }
        start = end - 1;
    }

    if closed {
        let closing = [pts[pts.len() - 1], pts[0]];
        f(&closing, false);
    }
}

// ============================================================================
// 5. Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    #[test]
    fn test_absolute_path_within_root_relative_root_anchored() {
        // Review finding: opening the host drawing via a relative path makes the
        // sandbox root relative (e.g. `.`); without anchoring, absolute xref paths
        // compared against an empty/relative prefix and escapes were mislabeled as
        // plain missing. Canonicalizing the root pins it to the process cwd.
        let cwd = std::env::current_dir().expect("cwd");
        let rel_root = std::path::PathBuf::from(".");
        let inside = cwd.join("some_xref.dxf");
        assert!(super::absolute_path_within_root(&inside.to_string_lossy(), &rel_root));
        assert!(!super::absolute_path_within_root("/definitely/elsewhere/x.dxf", &rel_root));
    }

    #[test]
    fn test_absolute_path_within_root_dotdot_at_root_is_noop() {
        // POSIX: `/..` == `/`, so `/x/../../tmp/xref_test/x.dxf` resolves to
        // `/tmp/xref_test/x.dxf` and must compare by its normalized form.
        use std::path::PathBuf;
        let root = PathBuf::from("/tmp/xref_test");
        assert!(super::absolute_path_within_root(
            "/tmp/xref_test/../../tmp/xref_test/x.dxf",
            &root
        ));
        // genuinely escaping paths still miscompare
        assert!(!super::absolute_path_within_root("/tmp/xref_test/../other/x.dxf", &root));
    }

    #[test]
    fn test_absolute_path_within_root_lexical() {
        use std::path::PathBuf;
        let root = PathBuf::from("/tmp/xref_test");
        assert!(super::absolute_path_within_root("/tmp/xref_test/missing.dxf", &root));
        assert!(super::absolute_path_within_root("/tmp/xref_test/sub/deep.dxf", &root));
        assert!(!super::absolute_path_within_root("/tmp/other_x/x.dxf", &root));
        // `/root/../outside` must not fake containment
        assert!(!super::absolute_path_within_root("/tmp/xref_test/../other_x/x.dxf", &root));
        assert!(super::absolute_path_within_root("/tmp/xref_test/./x.dxf", &root));
        // sibling dir sharing a name prefix is not containment
        assert!(!super::absolute_path_within_root("/tmp/xref_test2/x.dxf", &root));
    }

    use super::*;
    use acadrust::entities::{
        EntityCommon, ExtendedEntity, Face3D, InvisibleEdgeFlags, Mesh, PolyfaceFace,
        PolyfaceMesh, PolyfaceVertex, PolygonMeshEntity, PolygonMeshFlags, PolygonMeshVertex,
        ProxyEntityData,
    };
    use acadrust::objects::ProxyPayload;
    use acadrust::tables::BlockRecord;
    use acadrust::DxfWriter;
    use crate::cache_version::FileVersion;
    use crate::cad_trace::{enter_identity_stats, IdentityCounter, IdentityStats};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("cadpeek_fidelity_{}_{}", tag, nanos));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_dxf_with_xref(path: &Path, block_name: &str, xref_path: &str) {
        let mut doc = CadDocument::new();
        let mut br = BlockRecord::new(block_name);
        br.flags.is_xref = true;
        br.xref_path = xref_path.to_string();
        doc.block_records.add(br).unwrap();
        DxfWriter::new(&doc).write_to_file(path).unwrap();
    }

    /// `root/{decoy,outside_secret,TK}.dwg` plus `root/sub/host.dwg`: every directory in the
    /// chain holds a DWG, the layout that used to lift the sandbox root onto `root`.
    fn dwg_project(tag: &str) -> (PathBuf, PathBuf) {
        // Nest under a DWG-free directory so stray files in the temp dir never join the chain.
        let root = fs::canonicalize(make_temp_dir(tag)).unwrap().join("project");
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        for name in ["decoy.dwg", "outside_secret.dwg", "TK.dwg"] {
            fs::write(root.join(name), b"AC1032").unwrap();
        }
        let host = sub.join("host.dwg");
        fs::write(&host, b"AC1032").unwrap();
        (root, host)
    }

    #[test]
    fn default_and_explicit_strict_keep_parent_dir_root_inside_dwg_project() {
        let (root, host) = dwg_project("strict_dwg_project");
        let sub = host.parent().unwrap().to_path_buf();
        for raw in [None, Some(""), Some(" strict "), Some("same_dir"), Some("SAME_DIR_OR_SUBDIR")] {
            let policy = parse_xref_sandbox_value(raw, &host);
            assert_eq!(policy, XrefSandboxPolicy::StrictDir(sub.clone()), "{raw:?}");
            for escape in ["../outside_secret.dwg", "..\\outside_secret.dwg", "../TK.dwg"] {
                assert_eq!(resolve_xref_path_with_policy(escape, &host, &policy), None, "{raw:?} {escape}");
                assert_eq!(
                    resolve_external_path_inner(escape, &host, &policy, is_allowed_xref_extension),
                    Err("sandbox_traversal"),
                    "{raw:?} {escape}"
                );
            }
        }
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn project_root_policy_is_opt_in_and_stops_at_the_project() {
        let (root, host) = dwg_project("project_root_opt_in");
        let policy = parse_xref_sandbox_value(Some("Project_Root"), &host);
        assert_eq!(policy, XrefSandboxPolicy::StrictDir(root.clone()));
        // A sub-drawing climbs back to the project's title block (Windows or POSIX separators).
        let tk = root.join("TK.dwg");
        for raw in ["..\\TK.dwg", "../TK.dwg", " ../TK.dwg "] {
            assert_eq!(resolve_xref_path_with_policy(raw, &host, &policy), Some(tk.clone()), "{raw}");
        }
        // The walk stops at the first ancestor without a DWG, so the project's parent stays out.
        let outer = root.parent().unwrap().to_path_buf();
        fs::write(outer.join("x.dxf"), b"0\nEOF\n").unwrap();
        let beyond = resolve_external_path_inner("../../x.dxf", &host, &policy, is_allowed_xref_extension);
        assert_eq!(beyond, Err("sandbox_traversal"));
        // A drawing whose own directory holds no DWG never widens, even when opted in.
        let plain = root.join("plain");
        fs::create_dir_all(&plain).unwrap();
        let dxf_host = plain.join("host.dxf");
        write_dxf_with_xref(&dxf_host, "Out", "../outside_secret.dwg");
        let plain_policy = parse_xref_sandbox_value(Some("project_root"), &dxf_host);
        assert_eq!(plain_policy, XrefSandboxPolicy::StrictDir(plain.clone()));
        assert_eq!(resolve_xref_path_with_policy("../outside_secret.dwg", &dxf_host, &plain_policy), None);
        // Unknown spellings still fail closed rather than widening.
        assert_eq!(parse_xref_sandbox_value(Some("project"), &host), XrefSandboxPolicy::Disabled);
        let _ = fs::remove_dir_all(&outer);
    }

    #[test]
    fn xref_flags_distinguish_local_library_paths_from_missing_references() {
        let dir = make_temp_dir("xref_flags");
        let host = dir.join("host.dxf");
        DxfWriter::new(&CadDocument::new()).write_to_file(dir.join("library.dxf")).unwrap();
        let mut doc = CadDocument::new();
        let mut local = BlockRecord::new("Local");
        local.xref_path = "library.dxf".into();
        doc.block_records.add(local).unwrap();
        assert!(!crate::scene_ir::doc_has_any_wipeout_or_xref(&doc));
        assert!(resolve_xrefs_rs(&doc, &host, DEFAULT_XREF_MAX_DEPTH).is_empty());

        let mut overlay = BlockRecord::new("Overlay");
        overlay.flags.is_xref_overlay = true;
        overlay.xref_path = "EXTENSIONLESS".into();
        doc.block_records.add(overlay).unwrap();
        let mut attachment = BlockRecord::new("Attachment");
        attachment.flags.is_xref = true;
        doc.block_records.add(attachment).unwrap();
        assert!(crate::scene_ir::doc_has_any_wipeout_or_xref(&doc));
        let statuses = collect_xref_status_rs(&doc, &host);
        assert_eq!(statuses.len(), 2);
        assert!(statuses.iter().all(|s| !s.found));
        assert!(statuses.iter().any(|s| s.block_name == "Overlay" && s.is_overlay));
        assert!(statuses.iter().any(|s| s.block_name == "Attachment" && !s.is_overlay));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn test_xref_windows_normalization_and_cycle_guard() {
        let root = make_temp_dir("xref_cycle");
        let xref_dir = root.join("xref");
        fs::create_dir_all(&xref_dir).unwrap();

        let parent_file = root.join("main.dxf");
        let child_file = xref_dir.join("Floor_Plan.dxf");

        // Child references parent back using Windows-style backslash + different case -> cycle!
        write_dxf_with_xref(&child_file, "MAIN_BACK", r"..\MAIN.DXF");

        // Parent references child using Windows backslash path + case mismatch.
        let mut parent_doc = CadDocument::new();
        let mut br = BlockRecord::new("X_FLOOR");
        br.flags.is_xref = true;
        br.xref_path = r"C:\Work\CAD\XREF\floor_plan.dxf".to_string();
        parent_doc.block_records.add(br).unwrap();

        let mut missing_br = BlockRecord::new("X_MISSING");
        missing_br.flags.is_xref = true;
        missing_br.xref_path = r"D:\Missing\does_not_exist.dwg".to_string();
        parent_doc.block_records.add(missing_br).unwrap();

        DxfWriter::new(&parent_doc).write_to_file(&parent_file).unwrap();

        let statuses = collect_xref_status_rs(&parent_doc, &parent_file);
        assert_eq!(statuses.len(), 2);
        assert!(statuses[0].found);
        assert!(!statuses[1].found);

        let resolved = resolve_xrefs_rs(&parent_doc, &parent_file, DEFAULT_XREF_MAX_DEPTH);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].block_name, "X_FLOOR");
        // Cycle back to main.dxf must be blocked cleanly by visited stack!
        assert!(resolved[0].children.is_empty());

        // max_depth = 0 returns nothing
        assert!(resolve_xrefs_rs(&parent_doc, &parent_file, 0).is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_polyface_invisible_edge_and_dedup() {
        let mut pf = PolyfaceMesh::new();
        pf.add_vertex(PolyfaceVertex::from_xyz(0.0, 0.0, 0.0)); // 1
        pf.add_vertex(PolyfaceVertex::from_xyz(10.0, 0.0, 0.0)); // 2
        pf.add_vertex(PolyfaceVertex::from_xyz(10.0, 10.0, 0.0)); // 3
        pf.add_vertex(PolyfaceVertex::from_xyz(0.0, 10.0, 0.0)); // 4

        // Two triangles sharing diagonal (1-3), with diagonal marked invisible via negative index!
        pf.add_face(PolyfaceFace::triangle(1, 2, -3)); // 1->2, 2->3 visible; 3->1 invisible
        pf.add_face(PolyfaceFace::triangle(-1, 3, 4)); // 1->3 invisible; 3->4, 4->1 visible
        // Duplicate visible edge 2->1 (same as 1->2) should be deduplicated:
        pf.add_face(PolyfaceFace::triangle(2, -1, -3)); // only 2->1 visible

        let edges = collect_mesh_wireframe_edges(&EntityType::PolyfaceMesh(Box::new(pf)));
        // Only the 4 outer square edges should remain!
        assert_eq!(edges.len(), 4);
    }

    #[test]
    fn test_polygon_mesh_grid_and_closed_flags() {
        let mut pm = PolygonMeshEntity::new();
        pm.m_vertex_count = 3;
        pm.n_vertex_count = 4;
        for r in 0..3 {
            for c in 0..4 {
                pm.vertices
                    .push(PolygonMeshVertex::at(Vector3::new(c as f64, r as f64, 0.0)));
            }
        }

        // Open 3x4 grid: 3*3 + 2*4 = 17 edges
        let open_edges = collect_mesh_wireframe_edges(&EntityType::PolygonMesh(pm.clone()));
        assert_eq!(open_edges.len(), 17);

        // Closed in N (each row wraps around): 3*4 + 2*4 = 20 edges
        pm.flags |= PolygonMeshFlags::CLOSED_N;
        let closed_n_edges = collect_mesh_wireframe_edges(&EntityType::PolygonMesh(pm.clone()));
        assert_eq!(closed_n_edges.len(), 20);

        // Closed in M and N: 3*4 + 3*4 = 24 edges
        pm.flags |= PolygonMeshFlags::CLOSED_M;
        let closed_mn_edges = collect_mesh_wireframe_edges(&EntityType::PolygonMesh(pm));
        assert_eq!(closed_mn_edges.len(), 24);
    }

    #[test]
    fn test_face3d_and_mesh_dedup() {
        let mut f3d = Face3D::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(5.0, 0.0, 0.0),
            Vector3::new(5.0, 5.0, 0.0),
            Vector3::new(0.0, 5.0, 0.0),
        );
        let mut flags = InvisibleEdgeFlags::NONE;
        flags.set_second_invisible(true);
        f3d.invisible_edges = flags;
        let f_edges = collect_mesh_wireframe_edges(&EntityType::Face3D(Box::new(f3d)));
        assert_eq!(f_edges.len(), 3);

        // Two adjacent quads in a Mesh sharing the middle edge -> 7 unique edges
        let mesh = Mesh::from_quads(
            vec![
                Vector3::new(0.0, 0.0, 0.0),
                Vector3::new(1.0, 0.0, 0.0),
                Vector3::new(2.0, 0.0, 0.0),
                Vector3::new(0.0, 1.0, 0.0),
                Vector3::new(1.0, 1.0, 0.0),
                Vector3::new(2.0, 1.0, 0.0),
            ],
            &[(0, 1, 4, 3), (1, 2, 5, 4)],
        );
        let m_edges = collect_mesh_wireframe_edges(&EntityType::Mesh(Box::new(mesh)));
        assert_eq!(m_edges.len(), 7);
    }

    #[test]
    fn test_for_each_polyline_chunk_25k_closed() {
        let n = 25_000usize;
        let pts: Vec<(f64, f64)> = (0..n)
            .map(|i| {
                let a = (i as f64 / n as f64) * TAU;
                (a.cos() * 100.0, a.sin() * 100.0)
            })
            .collect();

        let mut chunks: Vec<(Vec<(f64, f64)>, bool)> = Vec::new();
        for_each_polyline_chunk(&pts, true, DEFAULT_POLYLINE_CHUNK_SIZE, |slice, closed| {
            assert!(slice.len() <= DEFAULT_POLYLINE_CHUNK_SIZE);
            assert!(slice.len() >= 2);
            chunks.push((slice.to_vec(), closed));
        });

        assert_eq!(chunks.len(), 8); // 7 open chunks + 1 closing 2-pt segment
        for pair in chunks.windows(2) {
            assert_eq!(pair[0].0.last().unwrap(), pair[1].0.first().unwrap());
            assert!(!pair[0].1);
        }
        assert_eq!(chunks.last().unwrap().0, vec![pts[n - 1], pts[0]]);

        let total_segments: usize = chunks.iter().map(|(c, _)| c.len() - 1).sum();
        assert_eq!(total_segments, n);
    }

    fn build_acgi_stream(records: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (rtype, payload) in records {
            let rec_size = (8 + payload.len()) as u32;
            body.extend_from_slice(&rec_size.to_le_bytes());
            body.extend_from_slice(&rtype.to_le_bytes());
            body.extend_from_slice(payload);
        }
        let total_size = (8 + body.len()) as u32;
        let rec_count = records.len() as u32;
        let mut out = Vec::with_capacity(total_size as usize);
        out.extend_from_slice(&total_size.to_le_bytes());
        out.extend_from_slice(&rec_count.to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn push_vec3(buf: &mut Vec<u8>, x: f64, y: f64, z: f64) {
        buf.extend_from_slice(&x.to_le_bytes());
        buf.extend_from_slice(&y.to_le_bytes());
        buf.extend_from_slice(&z.to_le_bytes());
    }

    #[test]
    fn proxy_stream_borrows_only_complete_records() {
        use std::borrow::Cow;
        let bytes = [0x9a, 0xbc, 0xde, 0xf0];
        let mut payload = ProxyPayload::from_bytes(&bytes);
        assert!(matches!(proxy_bytes(&payload), Cow::Borrowed(_)));
        assert_eq!(proxy_bytes(&payload).as_ref(), payload.data());
        let partial = ProxyPayload::from_bits(&bytes, 27);
        assert!(matches!(proxy_bytes(&partial), Cow::Owned(_)));
        assert_eq!(proxy_bytes(&partial).as_ref(), partial.data());
        let mut tail = payload.records[0].clone();
        tail.sequence += 1;
        tail.bit_offset = 16;
        tail.bit_count = 16;
        tail.data = bytes[2..].to_vec();
        payload.records[0].bit_count = 16;
        payload.records[0].data.truncate(2);
        payload.records.insert(0, tail);
        assert!(matches!(proxy_bytes(&payload), Cow::Owned(_)));
        assert_eq!(proxy_bytes(&payload).as_ref(), bytes);
    }

    #[test]
    fn proxy_hex_chunks_are_atomic_and_preserve_coordinate_fallback() {
        let mut polygon = 3u32.to_le_bytes().to_vec();
        for (x, y) in [(0., 0.), (10., 0.), (5., 10.)] {
            push_vec3(&mut polygon, x, y, 0.);
        }
        let stream = build_acgi_stream(&[(7, polygon)]);
        let encoded: String = stream.iter().map(|b| format!("{b:02x}")).collect();
        let (first, last) = encoded.split_at(28);
        for bad in ["", "f", "gg", "\u{4e00}0", "0\u{00e9}a"] {
            let codes = [
                (310, first.to_uppercase()), (310, bad.to_owned()), (310, last.to_owned()),
                (10, "21".into()), (20, "34".into()), (10, "23".into()), (20, "35".into()),
                (1, "anchor".into()),
            ];
            let (mut lines, mut texts, mut bounds) = (vec![], vec![], None);
            extract_from_dxf_codes(&codes, &DocDecodeCtx::default_western(),
                &mut lines, &mut texts, &mut bounds);
            if bad.is_empty() {
                assert_eq!(&lines[0][..3], &[(0., 0.), (10., 0.), (5., 10.)]);
                assert!(texts.is_empty());
            } else {
                assert_eq!(lines, [vec![(21., 34.), (23., 35.)]]);
                assert_eq!(texts.len(), 1);
                assert_eq!((texts[0].0, texts[0].1, texts[0].3.as_str()), (21., 34., "anchor"));
                assert!((texts[0].2 - 0.3).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn test_acgi_proxy_stream_decoding_and_placeholder() {
        // Record 1: Extents (0,0)-(100,50)
        let mut ext_payload = Vec::new();
        push_vec3(&mut ext_payload, 0.0, 0.0, 0.0);
        push_vec3(&mut ext_payload, 100.0, 50.0, 0.0);

        // Record 2: Circle at (50, 25) r=10 normal=(0,0,1)
        let mut circ_payload = Vec::new();
        push_vec3(&mut circ_payload, 50.0, 25.0, 0.0);
        circ_payload.extend_from_slice(&10.0f64.to_le_bytes());
        push_vec3(&mut circ_payload, 0.0, 0.0, 1.0);

        // Record 7: Polygon (triangle)
        let mut poly_payload = Vec::new();
        poly_payload.extend_from_slice(&3u32.to_le_bytes());
        push_vec3(&mut poly_payload, 0.0, 0.0, 0.0);
        push_vec3(&mut poly_payload, 10.0, 0.0, 0.0);
        push_vec3(&mut poly_payload, 5.0, 10.0, 0.0);

        // Record 9: Shell (3 vertices, 1 triangle face)
        let mut shell_payload = Vec::new();
        shell_payload.extend_from_slice(&3u32.to_le_bytes());
        push_vec3(&mut shell_payload, 20.0, 0.0, 0.0);
        push_vec3(&mut shell_payload, 30.0, 0.0, 0.0);
        push_vec3(&mut shell_payload, 25.0, 10.0, 0.0);
        shell_payload.extend_from_slice(&4u32.to_le_bytes()); // face_list_size = 4 i32s
        shell_payload.extend_from_slice(&3i32.to_le_bytes());
        shell_payload.extend_from_slice(&0i32.to_le_bytes());
        shell_payload.extend_from_slice(&1i32.to_le_bytes());
        shell_payload.extend_from_slice(&2i32.to_le_bytes());

        // Record 36: UnicodeText "TARCH_DOOR"
        let mut txt_payload = Vec::new();
        push_vec3(&mut txt_payload, 12.0, 34.0, 0.0);
        push_vec3(&mut txt_payload, 0.0, 0.0, 1.0);
        push_vec3(&mut txt_payload, 1.0, 0.0, 0.0);
        txt_payload.extend_from_slice(&3.5f64.to_le_bytes()); // height
        txt_payload.extend_from_slice(&1.0f64.to_le_bytes()); // width_factor
        txt_payload.extend_from_slice(&0.0f64.to_le_bytes()); // oblique
        for u in "TARCH_DOOR".encode_utf16().chain(std::iter::once(0)) {
            txt_payload.extend_from_slice(&u.to_le_bytes());
        }
        while (8 + txt_payload.len()) % 4 != 0 {
            txt_payload.push(0);
        }

        let stream = build_acgi_stream(&[
            (1, ext_payload.clone()),
            (2, circ_payload),
            (7, poly_payload),
            (9, shell_payload),
            (36, txt_payload),
        ]);

        let proxy_ent = EntityType::Extended(Box::new(ExtendedEntity {
            common: EntityCommon::default(),
            data: ExtendedEntityData::Proxy(ProxyEntityData {
                proxy_id: 498,
                class_id: 500,
                dxf_subclass: "TDbSym_Door".to_string(),
                version: 0,
                dwg_version: 0,
                maintenance_version: 0,
                from_dxf: false,
                graphics: ProxyPayload::from_bytes(&stream),
                payload: ProxyPayload::default(),
                text_payload: ProxyPayload::default(),
                object_ids: Vec::new(),
                dxf_data: Vec::new(),
            }),
        }));

        let fb = extract_proxy_fallback(&proxy_ent).expect("should extract proxy");
        assert_eq!(fb.class_name, "TDbSym_Door");
        assert!(!fb.is_placeholder);
        assert_eq!(fb.polylines.len(), 3); // circle + polygon + shell face
        assert_eq!(fb.polylines[0].len(), 33); // closed circle
        assert_eq!(fb.polylines[1].len(), 4); // closed polygon
        assert_eq!(fb.polylines[2].len(), 4); // closed shell triangle
        assert_eq!(fb.texts, vec![(12.0, 34.0, 3.5, "TARCH_DOOR".to_string())]);
        assert_eq!(fb.bounds, Some(((0.0, 0.0), (100.0, 50.0))));

        let mut doc = acadrust::CadDocument::new();
        doc.add_entity(proxy_ent).unwrap();
        let scene = crate::scene_ir::build_normalized_scene_with_opts(
            &doc, None, "Model", false, &[],
        ).unwrap();
        let parts: Vec<_> = scene.entities.iter()
            .filter(|e| e.etype == "ACAD_PROXY_ENTITY")
            .map(|e| e.sub_id.as_deref())
            .collect();
        assert_eq!(parts, [Some("p00000000"), Some("p00000001"), Some("p00000002")]);

        // Stream with only Extents -> honest placeholder [PROXY: TDbWall]
        let extents_only = build_acgi_stream(&[(1, ext_payload)]);
        let placeholder_ent = EntityType::Extended(Box::new(ExtendedEntity {
            common: EntityCommon::default(),
            data: ExtendedEntityData::Proxy(ProxyEntityData {
                proxy_id: 498,
                class_id: 501,
                dxf_subclass: "TDbWall".to_string(),
                version: 0,
                dwg_version: 0,
                maintenance_version: 0,
                from_dxf: false,
                graphics: ProxyPayload::from_bytes(&extents_only),
                payload: ProxyPayload::default(),
                text_payload: ProxyPayload::default(),
                object_ids: Vec::new(),
                dxf_data: Vec::new(),
            }),
        }));

        let fb2 = extract_proxy_fallback(&placeholder_ent).expect("should emit placeholder");
        assert!(fb2.is_placeholder);
        assert_eq!(fb2.placeholder_label.as_deref(), Some("[PROXY: TDbWall]"));
        assert_eq!(fb2.polylines.len(), 1);
        assert_eq!(fb2.polylines[0].len(), 5);
        assert_eq!(fb2.texts[0].3, "[PROXY: TDbWall]");
    }

    /// `host.dxf` attaching an empty `child.dxf` by relative path; returns the host path.
    fn write_closure(dir: &Path) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        DxfWriter::new(&CadDocument::new()).write_to_file(dir.join("child.dxf")).unwrap();
        let host = dir.join("host.dxf");
        write_dxf_with_xref(&host, "Child", "child.dxf");
        host
    }

    /// Dependencies recorded while resolving the XREFs of `host_path`.
    fn tracked_deps(host_path: &Path, policy: &XrefSandboxPolicy) -> XrefDependencies {
        let (doc, _) = load_cad_doc(host_path).unwrap();
        let mut deps = XrefDependencies::default();
        resolve_xrefs_tracked(&doc, host_path, DEFAULT_XREF_MAX_DEPTH, policy, Some(&mut deps), None);
        deps
    }

    /// `(doc_id, legacy_v1)` of the closure hosted at `host`, derived directly.
    fn closure_identity(host: &Path) -> (String, String) {
        let host_path = crate::scene_ir::scene_host_path(host);
        let policy = current_xref_sandbox_policy(&host_path);
        let deps = tracked_deps(&host_path, &policy);
        let version = FileVersion::read(&host_path, None).unwrap();
        (deps.doc_id(version, &policy, &host_path), deps.legacy_v1_token(version, &policy))
    }

    #[test]
    fn derive_request_identity_rejects_xref_rewritten_mid_request() {
        // a later derivation in the same request compares its XREF children
        // with the first one instead of silently returning the first identity.
        let dir = fs::canonicalize(make_temp_dir("midrequest_xref")).unwrap();
        let host = write_closure(&dir);
        let key = host.to_str().unwrap().to_owned();
        let host_path = crate::scene_ir::scene_host_path(&host);
        let policy = current_xref_sandbox_policy(&host_path);
        let version = FileVersion::read(&host_path, None).unwrap();
        let before = tracked_deps(&host_path, &policy);
        let derive = |deps: &XrefDependencies| {
            crate::doc_loader::derive_request_identity(&key, version, deps, &policy, &host_path)
        };
        let (first, again, after) = crate::doc_loader::with_request_snapshot(&key, || {
            let first = derive(&before);
            let again = derive(&tracked_deps(&host_path, &policy));
            write_dxf_with_xref(&dir.join("child.dxf"), "Grand", "grandchild.dxf");
            let after = derive(&tracked_deps(&host_path, &policy));
            (first, again, after)
        });
        let first = first.unwrap();
        assert!(first.0.starts_with("v2:"), "{first:?}");
        assert_eq!(again, Ok(first));
        let err = after.unwrap_err();
        assert!(err.starts_with("InputChanged"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doc_id_is_relocation_invariant() {
        let root = fs::canonicalize(make_temp_dir("relocation")).unwrap();
        let near = root.join("a");
        let far = root.join("b").join("deeper");
        write_closure(&near);
        fs::create_dir_all(&far).unwrap();
        for name in ["host.dxf", "child.dxf"] {
            fs::copy(near.join(name), far.join(name)).unwrap();
        }
        let (near_id, near_v1) = closure_identity(&near.join("host.dxf"));
        let (far_id, far_v1) = closure_identity(&far.join("host.dxf"));
        assert!(near_id.starts_with("v2:"), "{near_id}");
        assert_eq!(near_id, far_id);
        // The v1 token hashes absolute paths, so moving the closure changes it.
        assert_ne!(near_v1, far_v1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn doc_id_changes_when_child_changes() {
        let dir = fs::canonicalize(make_temp_dir("child_change")).unwrap();
        let host = write_closure(&dir);
        let child = dir.join("child.dxf");
        let original_bytes = fs::read(&child).unwrap();
        let (original, _) = closure_identity(&host);
        let mut edited = CadDocument::new();
        let line = acadrust::entities::Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0);
        edited.add_entity(EntityType::Line(line)).unwrap();
        DxfWriter::new(&edited).write_to_file(&child).unwrap();
        let (changed, _) = closure_identity(&host);
        assert!(changed.starts_with("v2:"), "{changed}");
        assert_ne!(changed, original);
        fs::write(&child, &original_bytes).unwrap();
        assert_eq!(closure_identity(&host).0, original);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doc_id_equals_host_token_without_closure() {
        let dir = fs::canonicalize(make_temp_dir("no_closure")).unwrap();
        let plain = dir.join("plain.dxf");
        DxfWriter::new(&CadDocument::new()).write_to_file(&plain).unwrap();
        // A closure the sandbox refuses to resolve records nothing either.
        let host = write_closure(&dir.join("disabled"));
        for (path, policy) in [
            (&plain, current_xref_sandbox_policy(&plain)),
            (&host, XrefSandboxPolicy::Disabled),
        ] {
            let deps = tracked_deps(path, &policy);
            assert!(deps.is_empty());
            let bytes = fs::read(path).unwrap();
            let token = format!("{:032x}-{}", xxhash_rust::xxh3::xxh3_128(&bytes), bytes.len());
            let version = FileVersion::read(path, None).unwrap();
            assert_eq!(deps.doc_id(version, &policy, path), token);
            assert_eq!(deps.identity(version, &policy, path), (token, None));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_v1_accepted_within_window() {
        let dir = fs::canonicalize(make_temp_dir("legacy_window")).unwrap();
        let (doc_id, legacy) = closure_identity(&write_closure(&dir));
        assert!(doc_id.starts_with("v2:"), "{doc_id}");
        assert_eq!(
            crate::doc_identity::doc_id_accepts(&legacy, &doc_id, Some(&legacy)),
            crate::doc_identity::ACCEPTS_LEGACY_V1_CURSORS
        );
        let tampered = format!("v2:{}", "0".repeat(32));
        assert!(!crate::doc_identity::doc_id_accepts(&tampered, &doc_id, Some(&legacy)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doc_id_counts_each_derivation_once() {
        let dir = fs::canonicalize(make_temp_dir("count_once")).unwrap();
        let host_path = crate::scene_ir::scene_host_path(&write_closure(&dir));
        let policy = current_xref_sandbox_policy(&host_path);
        let deps = tracked_deps(&host_path, &policy);
        let version = FileVersion::read(&host_path, None).unwrap();
        let stats = Arc::new(IdentityStats::default());
        let scope = enter_identity_stats(Some(stats.clone()));
        let first = deps.doc_id(version, &policy, &host_path);
        assert_eq!(deps.doc_id(version, &policy, &host_path), first);
        assert_eq!(stats.get(IdentityCounter::IdentityComputes), 2);
        let (doc_id, legacy) = deps.identity(version, &policy, &host_path);
        assert_eq!(doc_id, first);
        assert_eq!(legacy, Some(deps.legacy_v1_token(version, &policy)));
        assert_eq!(stats.get(IdentityCounter::IdentityComputes), 3);
        drop(scope);
        let stats = Arc::new(IdentityStats::default());
        let _scope = enter_identity_stats(Some(stats.clone()));
        let empty = XrefDependencies::default();
        assert_eq!(empty.doc_id(version, &policy, &host_path), version.token());
        assert_eq!(stats.get(IdentityCounter::IdentityComputes), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doc_id_same_for_noncanonical_host_spelling() {
        let dir = fs::canonicalize(make_temp_dir("noncanonical_host")).unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        DxfWriter::new(&CadDocument::new()).write_to_file(dir.join("child.dxf")).unwrap();
        write_dxf_with_xref(&dir.join("host.dxf"), "Child", "child.dxf");
        let canonical = dir.join("host.dxf");
        let spelled = dir.join("sub").join("..").join("host.dxf");
        let verified = crate::cache_version::verify_file_snapshot_version(&spelled, None).unwrap();
        assert!(verified.starts_with("v2:"), "{verified}");
        assert_eq!(crate::cache_version::verify_file_snapshot_version(&canonical, None), Ok(verified.clone()));
        let derived: Vec<String> = [&spelled, &canonical]
            .iter()
            .map(|path| {
                let host_path = crate::scene_ir::scene_host_path(path);
                let policy = current_xref_sandbox_policy(&host_path);
                let version = FileVersion::read(&host_path, None).unwrap();
                tracked_deps(&host_path, &policy).doc_id(version, &policy, &host_path)
            })
            .collect();
        assert_eq!(derived, [verified.clone(), verified]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_accepts_legacy_v1_cursor_for_xref_host() {
        use crate::cache_version::{verify_file_snapshot_version, verify_request_snapshot_version};
        let dir = fs::canonicalize(make_temp_dir("legacy_cursor")).unwrap();
        let host = write_closure(&dir);
        let host_str = host.to_str().unwrap().to_owned();
        let host_path = crate::scene_ir::scene_host_path(&host);
        let policy = current_xref_sandbox_policy(&host_path);
        let deps = tracked_deps(&host_path, &policy);
        assert!(!deps.is_empty());
        let version = FileVersion::read(&host_path, None).unwrap();
        let legacy = deps.legacy_v1_token(version, &policy);
        let doc_id = deps.doc_id(version, &policy, &host_path);
        assert!(doc_id.starts_with("v2:"), "{doc_id}");
        assert_ne!(legacy, doc_id);
        let assert_legacy_result = |res: Result<String, String>| {
            if crate::doc_identity::ACCEPTS_LEGACY_V1_CURSORS {
                assert_eq!(res, Ok(doc_id.clone()));
            } else {
                let err = res.unwrap_err();
                assert!(err.starts_with("InputChanged:"), "{err}");
            }
        };
        // Cold path: no cached scene for this drawing yet.
        assert_legacy_result(verify_file_snapshot_version(&host, Some(&legacy)));
        assert_eq!(verify_file_snapshot_version(&host, Some(&doc_id)), Ok(doc_id.clone()));
        // Scene cache hint path.
        crate::scene_ir::load_or_build_scene_with_rotate(&host_str, "Model", false).unwrap();
        assert_legacy_result(verify_file_snapshot_version(&host, Some(&legacy)));
        assert_eq!(verify_file_snapshot_version(&host, Some(&doc_id)), Ok(doc_id.clone()));
        // Request slot recorded by the scene load.
        let tampered = format!("v2:{}", "0".repeat(32));
        let (legacy_res, v2_res, rejected) = crate::doc_loader::with_request_snapshot(&host_str, || {
            crate::scene_ir::load_or_build_scene_with_rotate(&host_str, "Model", false).unwrap();
            (
                verify_request_snapshot_version(&host, Some(&legacy)),
                verify_request_snapshot_version(&host, Some(&doc_id)),
                verify_request_snapshot_version(&host, Some(&tampered)),
            )
        });
        assert_legacy_result(legacy_res);
        assert_eq!(v2_res, Ok(doc_id));
        let rejected = rejected.unwrap_err();
        assert!(rejected.starts_with("InputChanged:"), "{rejected}");
        let rejected = verify_file_snapshot_version(&host, Some(&tampered)).unwrap_err();
        assert!(rejected.starts_with("InputChanged:"), "{rejected}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scene_load_records_and_checks_request_identity() {
        // Parallel tests clear and evict the global scene cache. Keep the real loader and
        // cache, but run this test in its own process so every cache hit and miss is exact.
        const CHILD: &str = "CADPEEK_TEST_ISOLATED_SCENE_IDENTITY";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "fidelity_ext::tests::scene_load_records_and_checks_request_identity"])
                .env(CHILD, "1")
                .env("CADPEEK_SCENE_CACHE_MB", "128")
                .env_remove("CADPEEK_XREF_CACHE")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        use crate::doc_loader::{record_request_identity, request_doc_id, with_request_snapshot};
        use crate::scene_ir::{clear_scene_cache, load_or_build_scene_with_rotate};
        let dir = fs::canonicalize(make_temp_dir("scene_identity")).unwrap();
        let host = write_closure(&dir).to_str().unwrap().to_owned();
        let load = || load_or_build_scene_with_rotate(&host, "Model", false);
        let loaded = || load().unwrap_or_else(|e| panic!("scene load failed: {e}"));
        let other = format!("v2:{}", "0".repeat(32));

        // Building derives the identity once and records it for the request.
        let stats = Arc::new(IdentityStats::default());
        let scope = enter_identity_stats(Some(stats.clone()));
        let (built, recorded) = with_request_snapshot(&host, || (loaded(), request_doc_id(&host)));
        drop(scope);
        let doc_id = built.doc_id().unwrap().to_owned();
        assert!(doc_id.starts_with("v2:"), "{doc_id}");
        assert_eq!(recorded.as_deref(), Some(doc_id.as_str()));
        assert_eq!(stats.get(IdentityCounter::IdentityComputes), 1);

        // A cache hit under another recorded identity is rejected instead of mixed in.
        let err = with_request_snapshot(&host, || {
            record_request_identity(&host, &other, None).unwrap();
            load()
        })
        .err()
        .expect("the cached scene belongs to another identity");
        assert!(err.starts_with("InputChanged"), "{err}");

        // A cache hit under the same identity is compared, not derived again.
        let stats = Arc::new(IdentityStats::default());
        let scope = enter_identity_stats(Some(stats.clone()));
        let hit = with_request_snapshot(&host, || {
            record_request_identity(&host, &doc_id, None).unwrap();
            loaded()
        });
        drop(scope);
        assert!(Arc::ptr_eq(&hit, &built));
        assert_eq!(stats.get(IdentityCounter::IdentityComputes), 0);

        // An empty slot derives once from the cached dependencies; the next hit reuses it.
        let stats = Arc::new(IdentityStats::default());
        let scope = enter_identity_stats(Some(stats.clone()));
        let (first, second, recorded) =
            with_request_snapshot(&host, || (loaded(), loaded(), request_doc_id(&host)));
        drop(scope);
        assert!(Arc::ptr_eq(&first, &built) && Arc::ptr_eq(&second, &built));
        assert_eq!(recorded.as_deref(), Some(doc_id.as_str()));
        assert_eq!(stats.get(IdentityCounter::IdentityComputes), 1);

        // A rebuild derives from its own snapshot and also rejects another identity.
        clear_scene_cache();
        let err = with_request_snapshot(&host, || {
            record_request_identity(&host, &other, None).unwrap();
            load()
        })
        .err()
        .expect("the rebuilt scene belongs to another identity");
        assert!(err.starts_with("InputChanged"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }
}
