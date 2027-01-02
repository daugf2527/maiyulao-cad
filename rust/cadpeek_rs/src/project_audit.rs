//! Project-level orchestration for `audit <dir>`, `audit <x.dst>` and `inspect <x.dst>`.
//!
//! Every member drawing goes through the same authoritative chain as single-file `inspect`
//! (`FileVersion::read` -> `load_cad_doc` -> `unchanged` -> `with_request_version(inspect_doc_rs)`).
//! Its drawing number comes only from title blocks enumerated per [`SheetKey`] (the active
//! layout, model space, every paper layout, and each frame of a multi-frame active layout) or
//! from the sheet set's `Number`; `cad_sidecar` only performs pure reductions on those facts.
//! Member paths are reported relative to the audited directory or the `.dst` folder; sheet-set
//! references outside that folder are never loaded and report `<outside>` / `<missing>`.
//! The `project_graph` of `inspect <dir>` reduces its members through the same
//! [`reduce_loaded_member`] with the same [`PROJECT_LAYOUT`] / [`PROJECT_AUTO_ROTATE`].

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};

use acadrust::CadDocument;
use cad_sidecar::project_graph::FailedSheetFile;
use cad_sidecar::{DrawingNoSource, ProjectGraph, SheetMeta, SheetRecord, SheetSummary};
use cad_standards::{read_dst_file, StandardsError};
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};

use crate::batch_frames::{self, FramesOutput};
use crate::cache_version::check_cancelled_typed;
use crate::doc_identity::{normalize_closure_key, DOC_ID_FIELD, MISSING_KEY, OUTSIDE_KEY};
use crate::error_classify::CadError;
use crate::{InspectOutput, TitleBlockInfo};

/// Hard cap on `.dwg`/`.dxf`/`.dst` files discovered under an audited directory.
pub(crate) const MAX_PROJECT_FILES: usize = 2_000;
/// Directory levels below the audited root that are still walked.
pub(crate) const MAX_PROJECT_DIR_DEPTH: usize = 32;

const TITLE_BLOCK_ABSENT: &str = "title_block_absent";
const TITLE_BLOCK_CONFLICT: &str = "title_block_conflict";
const DIRECTORY_ERROR_PREFIX: &str = "Failed building ProjectGraph from directory: ";
const DST_ERROR_PREFIX: &str = "Failed building ProjectGraph from .dst: ";

/// Layout every project member is inspected with, whatever layout a directory inspect's
/// catalog rows use.
pub(crate) const PROJECT_LAYOUT: &str = "auto";
/// Automatic rotation of every project member's inspect.
pub(crate) const PROJECT_AUTO_ROTATE: bool = true;

/// One title-block location of a project member: the member's relative path, the layout
/// name, and the frame index (`None` for the layout-level title block).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct SheetKey {
    pub file: String,
    pub layout: String,
    pub frame_index: Option<usize>,
}

/// Trimmed title-block fields read at one [`SheetKey`]; empty strings are `None`.
#[derive(Clone, Debug)]
pub struct SheetTitleCandidate {
    pub key: SheetKey,
    pub drawing_no: Option<String>,
    pub drawing_title: Option<String>,
    pub scale: Option<String>,
    pub project: Option<String>,
    pub company: Option<String>,
}

impl SheetTitleCandidate {
    fn from_title_block(key: SheetKey, tb: &TitleBlockInfo) -> Self {
        Self {
            key,
            drawing_no: non_empty(&tb.drawing_no),
            drawing_title: non_empty(&tb.drawing_title),
            scale: non_empty(&tb.scale),
            project: non_empty(&tb.project),
            company: non_empty(&tb.company),
        }
    }
}

fn non_empty(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// A member drawing that was reduced into the project graph, with the `doc_id` derived by its
/// own request-scoped inspect (`file_path` of its sheet record equals `rel_path`).
pub(crate) struct ProjectMember {
    pub rel_path: String,
    pub doc_id: Option<String>,
}

/// A project graph plus the identities of the members it was reduced from.
pub(crate) struct ProjectAuditResult {
    pub graph: ProjectGraph,
    pub members: Vec<ProjectMember>,
    /// Member drawings to check before `max_files` (`.dst` files themselves are not counted).
    pub members_total: usize,
    /// Member drawings actually read, whether they loaded or failed.
    pub members_checked: usize,
    /// Consistency facts of the loaded members; `None` when the checks are not run.
    pub facts: Option<crate::plugin_host::OpaqueProjectFacts>,
}

/// Size limits of a project audit, named and defaulted like `inspect <dir>`.
/// `recursive` applies to directories only; `max_files` caps member drawings in both modes.
#[derive(Clone, Copy, Debug)]
pub struct ProjectAuditOptions {
    pub recursive: bool,
    pub max_files: Option<usize>,
}

impl Default for ProjectAuditOptions {
    fn default() -> Self {
        Self { recursive: true, max_files: None }
    }
}

/// Serialize `graph.sheets` with each member's `doc_id` as its first key: the identity of the
/// loaded member whose path equals `file_path`, or null for sheet-set entries and members
/// without one. Members never get `degraded_hints`, so this does not use `attach_agent_fields`.
pub(crate) fn project_graph_sheets_value(graph: &ProjectGraph, members: &[ProjectMember]) -> Value {
    let ids: BTreeMap<&str, Option<&str>> =
        members.iter().map(|m| (m.rel_path.as_str(), m.doc_id.as_deref())).collect();
    let sheets = graph.sheets.iter().map(|sheet| {
        let doc_id = if sheet.role == "dst_entry" {
            None
        } else {
            ids.get(sheet.file_path.as_str()).copied().flatten()
        };
        let doc_id = doc_id.map_or(Value::Null, |id| Value::String(id.to_owned()));
        let mut value = json!(sheet);
        if let Some(obj) = value.as_object_mut() {
            obj.shift_insert(0, DOC_ID_FIELD.to_owned(), doc_id);
        }
        value
    });
    Value::Array(sheets.collect())
}

/// The serialized `project_graph` whose `sheets` carry member identities.
pub(crate) fn project_graph_value(result: &ProjectAuditResult) -> Value {
    let mut value = json!(result.graph);
    value["sheets"] = project_graph_sheets_value(&result.graph, &result.members);
    value
}

/// A `.dst` sheet entry with a non-empty number or title; `file_key` is the sandbox-relative
/// member path, [`OUTSIDE_KEY`] or [`MISSING_KEY`].
#[derive(Clone, Debug)]
pub(crate) struct DstSheet {
    pub number: String,
    pub title: String,
    pub file_key: String,
}

/// Sheet entries of one `.dst` plus the loadable members inside the sandbox, as
/// `(relative key, canonical path)` in sheet-set order.
pub(crate) struct DstIndex {
    pub sheets: Vec<DstSheet>,
    pub members: Vec<(String, PathBuf)>,
}

/// Read a `.dst` and confine every referenced drawing to `sandbox_root` (a canonical path).
/// References that are unresolved or do not exist map to [`MISSING_KEY`]; symbolic links and
/// files outside the sandbox map to [`OUTSIDE_KEY`]. Neither is ever loaded.
///
/// The database is read through an absolute path: relative layout references are joined to
/// the `.dst` folder, and a relative folder would lose leading `..` components there.
pub(crate) fn read_dst_index(dst_path: &Path, sandbox_root: &Path) -> Result<DstIndex, StandardsError> {
    let db = cad_standards::read_dst_database(std::path::absolute(dst_path)?)?;
    let mut index = DstIndex { sheets: Vec::new(), members: Vec::new() };
    for sheet in db.sheets() {
        let number = sheet.prop("Number").unwrap_or("").trim().to_owned();
        let title = sheet.prop("Title").unwrap_or("").trim().to_owned();
        let resolved = sheet.named("Layout").map(|r| db.resolve_file(r)).unwrap_or_default();
        let file_key = match sandboxed_member(&resolved, sandbox_root) {
            Ok((key, canonical)) => {
                index.members.push((key.clone(), canonical));
                key
            }
            Err(key) => key.to_owned(),
        };
        if !number.is_empty() || !title.is_empty() {
            index.sheets.push(DstSheet { number, title, file_key });
        }
    }
    Ok(index)
}

fn sandboxed_member(resolved: &str, sandbox_root: &Path) -> Result<(String, PathBuf), &'static str> {
    if resolved.is_empty() {
        return Err(MISSING_KEY);
    }
    let path = Path::new(resolved);
    let canonical = path.canonicalize().map_err(|_| MISSING_KEY)?;
    let is_link = std::fs::symlink_metadata(path).map_or(true, |m| m.file_type().is_symlink());
    if is_link || !canonical.starts_with(sandbox_root) {
        return Err(OUTSIDE_KEY);
    }
    if !canonical.is_file() {
        return Err(MISSING_KEY);
    }
    let key = normalize_closure_key(&sandbox_root.to_string_lossy(), &canonical.to_string_lossy());
    Ok((key, canonical))
}

/// Enumerate the title blocks of one loaded member: the active layout's, every paper
/// layout's and model space's (an extra explicit `"Model"` inspect when the active layout is
/// a paper layout), and each frame's matched title block when the active layout holds two or
/// more frames. Layouts without a title block yield no candidate.
fn member_title_candidates(
    rel_path: &str,
    file_str: &str,
    doc: &CadDocument,
    inspect: &InspectOutput,
    frames: Option<&FramesOutput>,
) -> Result<Vec<SheetTitleCandidate>, String> {
    let mut out = Vec::new();
    let mut push = |layout: &str, frame_index: Option<usize>, tb: Option<&TitleBlockInfo>| {
        if let Some(tb) = tb {
            let key = SheetKey { file: rel_path.to_owned(), layout: layout.to_owned(), frame_index };
            out.push(SheetTitleCandidate::from_title_block(key, tb));
        }
    };
    push(&inspect.active_layout, None, inspect.title_block.as_ref());
    if inspect.raw_layout.eq_ignore_ascii_case("Model") {
        for paper in &inspect.paper_layouts_summary {
            push(&paper.name, None, paper.title_block.as_ref());
        }
    } else {
        crate::cache_version::check_cancelled()?;
        let model = crate::inspect_doc_rs(file_str, doc, inspect.probe.clone(), "Model", true)?;
        push(&model.active_layout, None, model.title_block.as_ref());
        for paper in model.paper_layouts_summary.iter().filter(|p| p.name != inspect.active_layout) {
            push(&paper.name, None, paper.title_block.as_ref());
        }
    }
    if let Some(frames) = frames.filter(|f| f.frames.len() >= 2) {
        for (i, frame) in frames.frames.iter().enumerate() {
            push(&frames.active_layout, Some(i), frame.title_block.as_ref());
        }
    }
    Ok(out)
}

enum DrawingNoPick<'a> {
    Absent,
    Unique(&'a SheetTitleCandidate),
    Conflict,
}

/// `group` is sorted by key, so the first candidate carrying the unique value is the source.
fn pick_drawing_no<'a>(group: &[&'a SheetTitleCandidate]) -> DrawingNoPick<'a> {
    let distinct: BTreeSet<&str> = group.iter().filter_map(|c| c.drawing_no.as_deref()).collect();
    match distinct.len() {
        0 => DrawingNoPick::Absent,
        1 => group
            .iter()
            .find(|c| c.drawing_no.is_some())
            .map_or(DrawingNoPick::Absent, |c| DrawingNoPick::Unique(c)),
        _ => DrawingNoPick::Conflict,
    }
}

/// Resolve the authoritative sheet metadata of one member. The active layout's group (its
/// layout-level title block and frames) decides first: one distinct drawing number is taken,
/// several give `None` + `title_block_conflict`, none defers to the other layouts under the
/// same rule; nothing at all gives `None` + `title_block_absent`. A non-empty `.dst` number
/// (and title) overrides the title blocks.
pub(crate) fn resolve_sheet_meta(
    active_layout: &str,
    candidates: &[SheetTitleCandidate],
    dst: Option<&DstSheet>,
) -> SheetMeta {
    let mut sorted: Vec<&SheetTitleCandidate> = candidates.iter().collect();
    sorted.sort_by(|a, b| a.key.cmp(&b.key));
    let (primary, others): (Vec<_>, Vec<_>) =
        sorted.into_iter().partition(|c| c.key.layout == active_layout);
    let pick = match pick_drawing_no(&primary) {
        DrawingNoPick::Absent => pick_drawing_no(&others),
        decided => decided,
    };
    let (selected, drawing_no_reason) = match pick {
        DrawingNoPick::Unique(c) => (Some(c), None),
        DrawingNoPick::Conflict => (None, Some(TITLE_BLOCK_CONFLICT.to_owned())),
        DrawingNoPick::Absent => (None, Some(TITLE_BLOCK_ABSENT.to_owned())),
    };
    let first_value = |field: fn(&SheetTitleCandidate) -> &Option<String>| {
        selected
            .and_then(|c| field(c).clone())
            .or_else(|| primary.iter().chain(&others).find_map(|c| field(c).clone()))
    };
    let mut drawing_title = first_value(|c| &c.drawing_title);
    let scale = first_value(|c| &c.scale);
    let mut drawing_no = selected.and_then(|c| c.drawing_no.clone());
    let mut drawing_no_source = selected.map(|c| DrawingNoSource {
        kind: "title_block".to_owned(),
        layout: Some(c.key.layout.clone()),
        frame_index: c.key.frame_index,
    });
    let mut drawing_no_reason = drawing_no_reason;
    if let Some(dst) = dst {
        if !dst.number.is_empty() {
            drawing_no = Some(dst.number.clone());
            drawing_no_source =
                Some(DrawingNoSource { kind: "sheet_set".to_owned(), layout: None, frame_index: None });
            drawing_no_reason = None;
        }
        if !dst.title.is_empty() {
            drawing_title = Some(dst.title.clone());
        }
    }
    SheetMeta {
        drawing_no,
        drawing_no_reason,
        drawing_no_source,
        drawing_title,
        scale,
        ..SheetMeta::default()
    }
}

/// Reduce one loaded member into a sidecar summary carrying its authoritative metadata.
fn reduce_member(
    rel_path: &str,
    doc: &CadDocument,
    active_layout: &str,
    candidates: &[SheetTitleCandidate],
    dst: Option<&DstSheet>,
) -> SheetSummary {
    crate::ensure_domain_hooks_registered();
    let meta = resolve_sheet_meta(active_layout, candidates, dst);
    SheetSummary::from_document_with_meta(rel_path, doc, &meta)
}

/// One member reduced into the project graph: its summary, its identity and, when requested,
/// its consistency facts.
pub(crate) struct ReducedMember {
    pub summary: SheetSummary,
    pub member: ProjectMember,
    pub facts: Option<crate::plugin_host::OpaqueProjectFacts>,
}

/// Inspect a loaded member with the project layout and rotation. It opens no request scope:
/// call it inside the caller's `with_request_version` scope for this document so that one
/// request derives the document identity only once.
pub(crate) fn project_inspect(
    file_str: &str,
    doc: &CadDocument,
    probe: crate::ProbeInfo,
) -> Result<InspectOutput, String> {
    crate::inspect_doc_rs(file_str, doc, probe, PROJECT_LAYOUT, PROJECT_AUTO_ROTATE)
}

/// The graph needs all sources (including layout precedence for a unique number).
/// Consistency counts sheets, so omit the active layout's first candidate only when a
/// frame already carries that same title block. Identical numbers alone are not enough.
fn consistency_titles<'a>(
    candidates: &'a [SheetTitleCandidate],
    inspect: &InspectOutput,
    frames: Option<&FramesOutput>,
) -> &'a [SheetTitleCandidate] {
    let (Some(layout), Some(frames), [first, rest @ ..]) = (&inspect.title_block, frames, candidates) else {
        return candidates;
    };
    if frames.active_layout != inspect.active_layout
        || frames.frames.len() < 2
        || first.key.layout != inspect.active_layout
        || first.key.frame_index.is_some()
    {
        return candidates;
    }
    // Both passes report the same block in drawing coordinates. Use exact geometry:
    // nearby titles, even with identical contents, are still independent evidence.
    let mut titles = frames.frames.iter().filter_map(|frame| frame.title_block.as_ref());
    if titles.any(|tb| {
        tb.source == layout.source
            && tb.bbox == layout.bbox
            && tb.fields == layout.fields
            && tb.drawing_no == layout.drawing_no
            && tb.drawing_title == layout.drawing_title
            && tb.project == layout.project
            && tb.company == layout.company
    }) {
        rest
    } else {
        candidates
    }
}

/// The single member reduction of every project graph (`audit <dir>`, `audit <x.dst>`,
/// `inspect <x.dst>` and `inspect <dir>`): enumerate the title blocks of a member inspected by
/// [`project_inspect`] (with frames detected under the same layout), resolve its metadata
/// against its sheet-set entry, and optionally collect its consistency facts.
pub(crate) fn reduce_loaded_member(
    rel: &str,
    file_str: &str,
    doc: &CadDocument,
    inspect: &InspectOutput,
    frames: Option<&FramesOutput>,
    dst: Option<&DstSheet>,
    collect_facts: bool,
) -> Result<ReducedMember, String> {
    let candidates = member_title_candidates(rel, file_str, doc, inspect, frames)?;
    crate::cache_version::check_cancelled()?;
    let summary = reduce_member(rel, doc, &inspect.active_layout, &candidates, dst);
    let facts = collect_facts
        .then(|| {
            let titles = consistency_titles(&candidates, inspect, frames);
            crate::plugin_host::collect_member_facts(rel, doc, inspect, titles)
        })
        .flatten();
    let member = ProjectMember { rel_path: rel.to_owned(), doc_id: inspect.doc_id.clone() };
    Ok(ReducedMember { summary, member, facts })
}

/// `message` with the code of the error that stopped the reading of a sheet set.
fn dst_error(message: String, err: &StandardsError) -> CadError {
    match err {
        StandardsError::Io(io) | StandardsError::Cad(acadrust::DxfError::Io(io)) => CadError::io(message, io),
        _ => CadError::runtime(message),
    }
}

/// Sheet-set entries by member key; a later entry for the same key replaces an earlier one.
pub(crate) fn dst_sheets_by_key(sheets: &[DstSheet]) -> BTreeMap<&str, &DstSheet> {
    sheets.iter().map(|s| (s.file_key.as_str(), s)).collect()
}

/// Join member summaries with the sheet-set entries into one project graph.
pub(crate) fn join_project_graph(summaries: Vec<SheetSummary>, dst_sheets: &[DstSheet]) -> ProjectGraph {
    let dst_entries: Vec<SheetRecord> = dst_sheets
        .iter()
        .map(|s| SheetRecord::dst_entry(&s.number, &s.title, &s.file_key))
        .collect();
    ProjectGraph::from_summaries_with_dst(summaries, &dst_entries)
}

/// Check whether a path has the `.dst` extension (case-insensitive).
pub use cad_runtime::agent_hints::is_dst_path;

/// Inspect an AutoCAD `.dst` Sheet Set directly, returning its sheet tree & `ProjectGraph`.
pub fn inspect_dst_path(path: &Path) -> Result<Value, CadError> {
    let tree = read_dst_file(path)
        .map_err(|e| dst_error(format!("Failed reading .dst sheet set: {e}"), &e))?;
    let result = dst_project_graph(path)?;
    Ok(json!({
        "ok": true,
        "format": "dst",
        "sheet_set": tree,
        "project_graph": project_graph_value(&result),
    }))
}

/// Summarize the selected documents only. Missing targets may be outside this selection.
/// `sheets` lists every member with its own `doc_id` first.
pub(crate) fn directory_graph_summary(
    graph: ProjectGraph,
    members: &[ProjectMember],
    failed: usize,
) -> Value {
    json!({
        "scope": "selected_files",
        "failed_files": failed,
        "sheets_count": graph.sheets.len(),
        "contradictions_count": graph.cross_sheet_contradictions.len(),
        "dangling_callouts_count": graph.dangling_callout_refs.len(),
        "detail_links_count": graph.detail_callout_links.len(),
        "cross_sheet_contradictions": graph.cross_sheet_contradictions,
        "dangling_callout_refs": graph.dangling_callout_refs,
        "sheets": project_graph_sheets_value(&graph, members),
    })
}

/// Project-level checks always use complete member drawings, not a drawing viewport.
pub fn validate_project_audit_region(has_bbox: bool, has_norm: bool) -> Result<(), CadError> {
    if has_bbox || has_norm {
        return Err(CadError::invalid_args(
            "directory and .dst audits do not support bbox or norm; audit a drawing file to filter by region",
        ));
    }
    Ok(())
}

/// Run multi-sheet `ProjectGraph` audit on a directory or `.dst` Sheet Set file.
pub fn audit_project_graph_path(
    path: &Path,
    opts: &ProjectAuditOptions,
) -> Result<Value, CadError> {
    audit_project_value(path, opts)
}

/// `audit <dir>` / `audit <x.dst>` root object (keys and order are part of the contract).
pub(crate) fn audit_project_value(path: &Path, opts: &ProjectAuditOptions) -> Result<Value, CadError> {
    crate::ensure_domain_hooks_registered();
    let collect_facts = !cad_kernel::project_consistency_disabled();
    let result = if path.is_dir() {
        build_directory_project(path, opts, collect_facts)?
    } else if is_dst_path(path) {
        build_sheet_set_project(path, opts, collect_facts)?
    } else {
        return Err(CadError::invalid_args(format!(
            "InvalidArgs: '{}' is neither a directory nor a .dst sheet set",
            path.display()
        )));
    };
    let out = audit_root_value(&result);
    crate::cad_flow_step!(
        "project.audit",
        crate::cad_trace::compact_path(&path.to_string_lossy()),
        format!(
            "sheets={},dangling={},contradictions={}",
            result.graph.sheets.len(),
            result.graph.dangling_callout_refs.len(),
            result.graph.cross_sheet_contradictions.len()
        )
    );
    Ok(out)
}

/// The `project_graph` of `inspect <x.dst>`; identical to the one `audit <x.dst>` reports.
pub(crate) fn dst_project_graph(path: &Path) -> Result<ProjectAuditResult, CadError> {
    crate::ensure_domain_hooks_registered();
    build_sheet_set_project(path, &ProjectAuditOptions::default(), false)
}

fn audit_root_value(result: &ProjectAuditResult) -> Value {
    let graph = &result.graph;
    let (consistency, unavailable_reason) = match &result.facts {
        Some(facts) if result.members_checked < result.members_total => (
            facts.check_json(true),
            Value::Null,
        ),
        Some(facts) => (facts.check_json(false), Value::Null),
        None => (Value::Null, json!("disabled")),
    };
    json!({
        "ok": true,
        "mode": "project_graph",
        "sheets_count": graph.sheets.len(),
        "members_total": result.members_total,
        "members_checked": result.members_checked,
        "failed_files_count": graph.failed_files.len(),
        "contradictions_count": graph.cross_sheet_contradictions.len(),
        "dangling_callouts_count": graph.dangling_callout_refs.len(),
        "degraded": graph.degraded,
        "degraded_reasons": graph.degraded_reasons,
        "project_graph": project_graph_value(result),
        "project_consistency": consistency,
        "project_consistency_unavailable_reason": unavailable_reason,
    })
}

/// Sort by relative path and keep at most `cap` entries; returns whether any were dropped.
fn cap_project_files(files: &mut Vec<(String, PathBuf)>, cap: usize) -> bool {
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let over = files.len() > cap;
    files.truncate(cap);
    over
}

/// Keep the first `max_files` members; the reason records the limit and the count before it.
fn cap_members(members: &mut Vec<(String, PathBuf)>, max_files: Option<usize>) -> Option<String> {
    let total = members.len();
    let limit = max_files.filter(|&n| total > n)?;
    members.truncate(limit);
    Some(format!("max_files_truncated(limit={limit},total={total})"))
}

fn build_directory_project(
    root: &Path,
    opts: &ProjectAuditOptions,
    collect_facts: bool,
) -> Result<ProjectAuditResult, CadError> {
    let canon_root = root
        .canonicalize()
        .map_err(|e| CadError::io(format!("{DIRECTORY_ERROR_PREFIX}{e}"), &e))?;
    let found = match batch_frames::discover_project_files(
        &root.to_string_lossy(),
        opts.recursive,
        MAX_PROJECT_DIR_DEPTH,
    ) {
        Ok(found) => found,
        Err(e) => {
            // The walk still reports text. If it was cancelled, that error stays without the prefix.
            check_cancelled_typed()?;
            return Err(CadError::from(format!("{DIRECTORY_ERROR_PREFIX}{e}")));
        }
    };
    let mut listed = found.files;
    listed.extend(found.dst_files);
    let files_limited = cap_project_files(&mut listed, MAX_PROJECT_FILES);
    let (dst_files, mut members): (Vec<_>, Vec<_>) =
        listed.into_iter().partition(|(_, path)| is_dst_path(path));

    let mut dst_sheets = Vec::new();
    let mut seen: HashSet<PathBuf> = members.iter().filter_map(|(_, p)| p.canonicalize().ok()).collect();
    for (rel, dst_path) in &dst_files {
        check_cancelled_typed()?;
        let index = read_dst_index(dst_path, &canon_root).map_err(|e| {
            dst_error(format!("{DIRECTORY_ERROR_PREFIX}failed to parse .dst sheet set {rel}: {e}"), &e)
        })?;
        dst_sheets.extend(index.sheets);
        for (key, canonical) in index.members {
            if seen.insert(canonical.clone()) {
                members.push((key, canonical));
            }
        }
    }

    let mut reasons = Vec::new();
    if !found.skipped_dirs.is_empty() {
        reasons.push(format!("skipped_unreadable_dirs({})", found.skipped_dirs.len()));
    }
    if files_limited {
        reasons.push(format!("project_graph_limit_reached(files={MAX_PROJECT_FILES})"));
    }
    if found.depth_limited {
        reasons.push(format!("project_graph_limit_reached(depth={MAX_PROJECT_DIR_DEPTH})"));
    }
    let members_total = members.len();
    reasons.extend(cap_members(&mut members, opts.max_files));
    assemble_project(&members, members_total, &dst_sheets, reasons, collect_facts)
}

fn build_sheet_set_project(
    dst_path: &Path,
    opts: &ProjectAuditOptions,
    collect_facts: bool,
) -> Result<ProjectAuditResult, CadError> {
    let parent = dst_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let sandbox = parent
        .canonicalize()
        .map_err(|e| CadError::io(format!("{DST_ERROR_PREFIX}{e}"), &e))?;
    let index = read_dst_index(dst_path, &sandbox).map_err(|e| {
        let name = dst_path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
        dst_error(format!("{DST_ERROR_PREFIX}failed to parse .dst sheet set {name}: {e}"), &e)
    })?;
    let mut seen = HashSet::new();
    let mut members: Vec<(String, PathBuf)> =
        index.members.into_iter().filter(|(_, canonical)| seen.insert(canonical.clone())).collect();
    let members_total = members.len();
    let reasons = cap_members(&mut members, opts.max_files).into_iter().collect();
    assemble_project(&members, members_total, &index.sheets, reasons, collect_facts)
}

/// Read members in bounded windows using the isolated `batch_rayon_pool()` (<= 4 workers,
/// 8 MiB stack, mega files >= 10 MiB serialized via `mega_file_gate()`), preserving exact
/// deterministic member order and purging mimalloc thread-local heaps on completion.
fn assemble_project(
    members: &[(String, PathBuf)],
    members_total: usize,
    dst_sheets: &[DstSheet],
    mut reasons: Vec<String>,
    collect_facts: bool,
) -> Result<ProjectAuditResult, CadError> {
    const MEGA_FILE_THRESHOLD_BYTES: u64 = 10 * 1024 * 1024;
    let dst_by_key = dst_sheets_by_key(dst_sheets);
    let mut summaries = Vec::with_capacity(members.len());
    let mut loaded = Vec::with_capacity(members.len());
    let mut failed = Vec::new();
    let mut frame_errors = 0usize;
    let mut facts = if collect_facts {
        crate::plugin_host::new_project_facts()
    } else {
        None
    };

    let request = cad_kernel::request_ctx::RequestContext::capture();
    let pool = if members.len() >= 2 {
        batch_frames::batch_rayon_pool()
    } else {
        None
    };
    let batch_size = pool.as_ref().map_or(1, |p| p.current_num_threads());
    let mut idx = 0usize;
    while idx < members.len() {
        check_cancelled_typed()?;
        let window = &members[idx..members.len().min(idx + batch_size)];
        let count = window
            .iter()
            .position(|(_, path)| {
                std::fs::metadata(path).is_ok_and(|m| m.len() >= MEGA_FILE_THRESHOLD_BYTES)
            })
            .unwrap_or(window.len());
        let results: Vec<Result<MemberRead, FailedSheetFile>> = if count == 0 {
            let _permit = crate::cache_version::wait_for_key(batch_frames::mega_file_gate())?;
            check_cancelled_typed()?;
            let (rel, path) = &window[0];
            vec![read_member(rel, path, dst_by_key.get(rel.as_str()).copied(), collect_facts)]
        } else if let Some(pool) = pool.as_ref() {
            pool.install(|| {
                (0..count)
                    .into_par_iter()
                    .map(|i| {
                        let (rel, path) = &window[i];
                        request.run(|| {
                            read_member(
                                rel,
                                path,
                                dst_by_key.get(rel.as_str()).copied(),
                                collect_facts,
                            )
                        })
                    })
                    .collect()
            })
        } else {
            let (rel, path) = &window[0];
            vec![read_member(rel, path, dst_by_key.get(rel.as_str()).copied(), collect_facts)]
        };
        idx += results.len();
        for outcome in results {
            match outcome {
                Ok((reduced, frame_failed)) => {
                    summaries.push(reduced.summary);
                    loaded.push(reduced.member);
                    frame_errors += usize::from(frame_failed);
                    if let (Some(all), Some(one)) = (facts.as_mut(), reduced.facts) {
                        all.extend_box(one.as_any_box());
                    }
                }
                Err(member) => failed.push(member),
            }
        }
    }
    if let Some(pool) = pool {
        pool.broadcast(|_| crate::maybe_trim_heap(60_000));
    }
    check_cancelled_typed()?;

    let mut graph = join_project_graph(summaries, dst_sheets);
    if frame_errors > 0 {
        reasons.push(format!("frame_detection_failed({frame_errors})"));
    }
    if !failed.is_empty() {
        reasons.push(format!("project_graph_failed_files({})", failed.len()));
    }
    if !reasons.is_empty() {
        graph.degraded = true;
        graph.degraded_reasons.extend(reasons);
    }
    graph.failed_files = failed;
    Ok(ProjectAuditResult { graph, members: loaded, members_total, members_checked: members.len(), facts })
}

type MemberRead = (ReducedMember, bool);

/// Load, inspect and reduce one member; the member carries the identity derived inside the
/// request scope, the boolean reports a frame-detection failure, and the facts are collected
/// from the loaded document when `collect_facts` is set.
/// A member that cannot be read does not stop the project: the error is its `failed_files` row,
/// whose text never contains the member's host path (it is replaced by `rel`).
fn read_member(
    rel: &str,
    path: &Path,
    dst: Option<&DstSheet>,
    collect_facts: bool,
) -> Result<MemberRead, FailedSheetFile> {
    let file_str = path.to_string_lossy().into_owned();
    let res = panic::catch_unwind(AssertUnwindSafe(|| -> Result<MemberRead, String> {
        crate::cache_version::check_cancelled()?;
        let version = crate::cache_version::FileVersion::read(path, None)?;
        let (doc, probe) = crate::load_cad_doc(path)?;
        if !version.unchanged(path) {
            return Err("InputChanged: drawing changed during request".into());
        }
        let inspect = crate::doc_loader::with_request_version(&file_str, version, || {
            project_inspect(&file_str, &doc, probe)
        })?;
        let frames = batch_frames::detect_frames_from_loaded(
            &file_str,
            &doc,
            &inspect,
            PROJECT_LAYOUT,
            PROJECT_AUTO_ROTATE,
        );
        let reduced =
            reduce_loaded_member(rel, &file_str, &doc, &inspect, frames.as_ref().ok(), dst, collect_facts)?;
        let visible = inspect.visible_entities;
        drop(inspect);
        drop(doc);
        crate::maybe_trim_heap(visible);
        Ok((reduced, frames.is_err()))
    }));
    res.unwrap_or_else(|_| Err("Internal panic while parsing drawing".to_owned()))
        .map_err(|e| FailedSheetFile { file_path: rel.to_owned(), error: e.replace(&file_str, rel) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(layout: &str, frame_index: Option<usize>, no: Option<&str>, title: Option<&str>) -> SheetTitleCandidate {
        SheetTitleCandidate {
            key: SheetKey { file: "a.dwg".into(), layout: layout.into(), frame_index },
            drawing_no: no.map(str::to_owned),
            drawing_title: title.map(str::to_owned),
            scale: None,
            project: None,
            company: None,
        }
    }

    fn source(meta: &SheetMeta) -> Option<(String, Option<String>, Option<usize>)> {
        meta.drawing_no_source.as_ref().map(|s| (s.kind.clone(), s.layout.clone(), s.frame_index))
    }

    #[test]
    fn unique_value_in_active_layout_is_taken_with_its_source() {
        let cands = [
            cand("Model", Some(1), Some("A-01"), None),
            cand("Model", None, Some("A-01"), Some("Plan")),
            cand("Sheet", None, Some("B-02"), None),
        ];
        let meta = resolve_sheet_meta("Model", &cands, None);
        assert_eq!(meta.drawing_no.as_deref(), Some("A-01"));
        assert_eq!(meta.drawing_no_reason, None);
        assert_eq!(source(&meta), Some(("title_block".into(), Some("Model".into()), None)));
        assert_eq!(meta.drawing_title.as_deref(), Some("Plan"));
    }

    #[test]
    fn distinct_values_in_active_layout_conflict() {
        let cands = [
            cand("Model", Some(0), Some("A-01"), None),
            cand("Model", Some(1), Some("A-02"), None),
            cand("Sheet", None, Some("B-02"), None),
        ];
        let meta = resolve_sheet_meta("Model", &cands, None);
        assert_eq!(meta.drawing_no, None);
        assert_eq!(meta.drawing_no_reason.as_deref(), Some(TITLE_BLOCK_CONFLICT));
        assert_eq!(meta.drawing_no_source, None);
    }

    #[test]
    fn no_value_anywhere_is_absent() {
        let cands = [cand("Model", None, None, Some("Plan"))];
        let meta = resolve_sheet_meta("Model", &cands, None);
        assert_eq!(meta.drawing_no, None);
        assert_eq!(meta.drawing_no_reason.as_deref(), Some(TITLE_BLOCK_ABSENT));
        assert_eq!(meta.drawing_title.as_deref(), Some("Plan"));
        let meta = resolve_sheet_meta("Model", &[], None);
        assert_eq!(meta.drawing_no_reason.as_deref(), Some(TITLE_BLOCK_ABSENT));
        assert_eq!(meta.drawing_title, None);
    }

    #[test]
    fn empty_active_layout_falls_back_to_other_layouts() {
        let cands = [
            cand("Model", None, None, None),
            cand("ISO A3", None, Some("OFFICE_001"), Some("Office Layout")),
        ];
        let meta = resolve_sheet_meta("Model", &cands, None);
        assert_eq!(meta.drawing_no.as_deref(), Some("OFFICE_001"));
        assert_eq!(source(&meta), Some(("title_block".into(), Some("ISO A3".into()), None)));
        assert_eq!(meta.drawing_title.as_deref(), Some("Office Layout"));

        let conflicting = [cand("P1", None, Some("X-1"), None), cand("P2", None, Some("X-2"), None)];
        let meta = resolve_sheet_meta("Model", &conflicting, None);
        assert_eq!(meta.drawing_no_reason.as_deref(), Some(TITLE_BLOCK_CONFLICT));
    }

    #[test]
    fn sheet_set_number_and_title_override_title_blocks() {
        let cands = [
            cand("Model", Some(0), Some("A-01"), None),
            cand("Model", Some(1), Some("A-02"), Some("Plan")),
        ];
        let dst = DstSheet { number: "S-9".into(), title: "Set Title".into(), file_key: "a.dwg".into() };
        let meta = resolve_sheet_meta("Model", &cands, Some(&dst));
        assert_eq!(meta.drawing_no.as_deref(), Some("S-9"));
        assert_eq!(meta.drawing_no_reason, None);
        assert_eq!(source(&meta), Some(("sheet_set".into(), None, None)));
        assert_eq!(meta.drawing_title.as_deref(), Some("Set Title"));

        let untitled = DstSheet { number: String::new(), title: "Only Title".into(), file_key: "a.dwg".into() };
        let meta = resolve_sheet_meta("Model", &[cand("Model", None, Some("A-01"), None)], Some(&untitled));
        assert_eq!(meta.drawing_no.as_deref(), Some("A-01"));
        assert_eq!(source(&meta), Some(("title_block".into(), Some("Model".into()), None)));
        assert_eq!(meta.drawing_title.as_deref(), Some("Only Title"));
    }

    #[test]
    fn cap_project_files_sorts_then_truncates() {
        let mut files: Vec<(String, PathBuf)> =
            ["c.dxf", "a.dxf", "b.dst"].iter().map(|n| (n.to_string(), PathBuf::from(n))).collect();
        assert!(cap_project_files(&mut files, 2));
        assert_eq!(files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["a.dxf", "b.dst"]);
        assert!(!cap_project_files(&mut files, 2));
        assert_eq!(files.len(), 2);
    }

    fn audit_error(path: &Path) -> CadError {
        audit_project_graph_path(path, &ProjectAuditOptions::default()).expect_err("the audit must fail")
    }

    #[test]
    fn a_cancelled_audit_reports_the_cancellation_alone() {
        let dir = tempfile::tempdir().unwrap();
        // The walk checks for cancellation at every entry.
        std::fs::write(dir.path().join("a.dxf"), b"").unwrap();
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let err = cad_kernel::request_ctx::with_request(Some(flag), || audit_error(dir.path()));
        assert_eq!(err, CadError::cancelled("request cancelled"));
        assert_eq!(err.to_string(), "Cancelled: request cancelled");
    }

    #[test]
    fn a_path_that_is_no_project_is_an_invalid_argument() {
        let err = audit_error(Path::new("a.txt"));
        assert_eq!(err.classify().code, "INVALID_ARGS");
        assert_eq!(err.to_string(), "InvalidArgs: 'a.txt' is neither a directory nor a .dst sheet set");
    }

    #[test]
    fn a_member_that_cannot_be_read_is_a_failed_file_without_its_host_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("empty.dxf"), b"").unwrap();
        let value = audit_project_graph_path(dir.path(), &ProjectAuditOptions::default()).unwrap();
        assert_eq!(
            value["project_graph"]["failed_files"],
            json!([{ "file_path": "empty.dxf", "error": "EmptyFile: empty.dxf" }])
        );
    }

    #[test]
    fn sheet_key_serializes_null_frame_index() {
        let key = SheetKey { file: "a.dwg".into(), layout: "Model".into(), frame_index: None };
        assert_eq!(
            serde_json::to_value(&key).expect("serialize"),
            json!({"file": "a.dwg", "layout": "Model", "frame_index": null})
        );
    }
}
