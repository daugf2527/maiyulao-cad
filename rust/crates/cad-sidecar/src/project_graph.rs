//! Multi-sheet `ProjectIR` relational join & cross-drawing contradiction detector.
//!
//! Scans a directory of `.dwg`/`.dxf` drawings and/or an Autodesk `.dst` sheet set
//! (`acadrust::sheet_set::SheetSetDatabase`) to build a unified [`ProjectGraph`]:
//! - `sheets`: per-drawing metadata (`drawing_no`, `drawing_title`, `scale`, `file_path`, `discipline`)
//! - `global_design_params`: concrete grade, rebar grade, seismic grade, general tolerance from notes sheets
//! - `schedule_definitions`: door/window/equipment schedule specs & quantities
//! - `detail_callout_links` & `dangling_callout_refs`: detail index callouts (`3 / J-05`, `DETAIL 3 / A-201`)
//! - `cross_sheet_contradictions`: equipment/parameter mismatches & schedule-vs-plan count/omission mismatches
//!
//! This module holds no keyword list or regex. Title metadata, discipline, sheet role, design
//! parameters, schedules, equipment tags, detail callouts and plan tags come from the domain
//! layer through [`register_project_lexicon_hooks`]; when nothing is registered or domain
//! lexicons are ablated through the shared `cad_kernel` switch, the graph is structure-only.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use acadrust::sheet_set::SheetSetDatabase;
use acadrust::{
    CadDocument, DwgReadOptions, DwgReader, DxfReader, DxfReaderConfiguration, EntityType,
};
use serde::{Deserialize, Serialize};

/// Errors produced while loading or assembling a [`ProjectGraph`].
#[derive(Debug)]
pub enum ProjectGraphError {
    Io(std::io::Error),
    CadParse { path: PathBuf, message: String },
    DstParse { path: PathBuf, message: String },
}

impl fmt::Display for ProjectGraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::CadParse { path, message } => {
                write!(f, "failed to parse CAD file {}: {message}", path.display())
            }
            Self::DstParse { path, message } => {
                write!(f, "failed to parse .dst sheet set {}: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for ProjectGraphError {}

impl From<std::io::Error> for ProjectGraphError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// Metadata for a single sheet in the project drawing set.
///
/// `drawing_no` is `""` in memory when no drawing number is known and serializes as JSON `null`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SheetRecord {
    #[serde(serialize_with = "serialize_empty_as_null", deserialize_with = "deserialize_null_as_empty")]
    pub drawing_no: String,
    pub drawing_title: String,
    pub scale: Option<String>,
    pub file_path: String,
    pub discipline: String,
    pub role: String,
    /// Why `drawing_no` is missing (only set by [`SheetSummary::from_document_with_meta`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawing_no_reason: Option<String>,
    /// Where an authoritative `drawing_no` came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawing_no_source: Option<DrawingNoSource>,
}

impl SheetRecord {
    /// A `.dst` sheet-set entry for a sheet that may not be loaded as a document.
    pub fn dst_entry(drawing_no: &str, drawing_title: &str, file_path: &str) -> Self {
        let drawing_no_source = (!drawing_no.is_empty()).then(|| DrawingNoSource {
            kind: "sheet_set".to_string(),
            layout: None,
            frame_index: None,
        });
        Self {
            drawing_no: drawing_no.to_string(),
            drawing_title: drawing_title.to_string(),
            scale: None,
            file_path: file_path.to_string(),
            discipline: sheet_discipline(drawing_no, drawing_title),
            role: "dst_entry".to_string(),
            drawing_no_reason: None,
            drawing_no_source,
        }
    }
}

/// Origin of an authoritative `drawing_no`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DrawingNoSource {
    /// `"title_block"` or `"sheet_set"`.
    pub kind: String,
    pub layout: Option<String>,
    pub frame_index: Option<usize>,
}

/// Authoritative per-sheet metadata injected by the orchestrator into
/// [`SheetSummary::from_document_with_meta`].
///
/// Callers always construct it with `..SheetMeta::default()` so fields can be appended later.
/// - `drawing_no`: authoritative value (already trimmed); `None` means no authoritative value.
///   It never falls back to the sidecar's own text extraction.
/// - `drawing_no_reason`: required when `drawing_no` is `None`
///   (`"title_block_absent"` | `"title_block_conflict"`).
/// - `drawing_no_source`: the layout/frame or sheet set the value came from.
/// - `drawing_title` / `scale`: `None` keeps the title and scale read by the registered
///   `title_metadata` hook (empty title / no scale when no hook is registered or lexicons are ablated).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SheetMeta {
    pub drawing_no: Option<String>,
    pub drawing_no_reason: Option<String>,
    pub drawing_no_source: Option<DrawingNoSource>,
    pub drawing_title: Option<String>,
    pub scale: Option<String>,
}

fn serialize_empty_as_null<S: serde::Serializer>(s: &str, ser: S) -> Result<S::Ok, S::Error> {
    if s.is_empty() {
        ser.serialize_none()
    } else {
        ser.serialize_str(s)
    }
}

fn deserialize_null_as_empty<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(de)?.unwrap_or_default())
}

/// A project-wide engineering parameter extracted from general-notes sheets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GlobalDesignParam {
    pub category: String,
    pub name: String,
    pub value: String,
    pub source_sheet: String,
    pub raw_text: String,
}

/// A door, window, or equipment definition extracted from schedule/system sheets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScheduleDefinition {
    pub tag: String,
    pub kind: String,
    pub spec: String,
    pub width_mm: Option<f64>,
    pub height_mm: Option<f64>,
    pub fire_rating: Option<String>,
    pub quantity: Option<usize>,
    pub source_sheet: String,
    pub attributes: BTreeMap<String, String>,
}

/// A detail callout bubble/reference pointing from one sheet to another sheet & detail label.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DetailCalloutLink {
    pub source_sheet: String,
    pub detail_label: String,
    pub target_drawing_no: String,
    pub raw_text: String,
    pub location: [f64; 2],
    pub resolved: bool,
    pub target_file_path: Option<String>,
    pub target_detail_found: bool,
}

/// A detail callout whose target sheet or target detail label does not exist in the project.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DanglingCalloutRef {
    pub source_sheet: String,
    pub detail_label: String,
    pub target_drawing_no: String,
    pub reason: String,
    pub raw_text: String,
    pub location: [f64; 2],
}

/// Classification of cross-sheet engineering contradictions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContradictionKind {
    EquipmentParameterMismatch,
    SchedulePlanCountMismatch,
    ScheduleMissingTag,
}

/// A detected contradiction between two or more sheets in the project set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CrossSheetContradiction {
    pub kind: ContradictionKind,
    pub tag: String,
    pub expected: String,
    pub observed: String,
    pub source_sheets: Vec<String>,
    pub detail: String,
}

/// A CAD file in the project directory that failed header/parse validation (`#4.14`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FailedSheetFile {
    pub file_path: String,
    pub error: String,
}

/// Unified multi-sheet relational graph across an engineering drawing set.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectGraph {
    pub sheets: Vec<SheetRecord>,
    pub global_design_params: Vec<GlobalDesignParam>,
    pub schedule_definitions: Vec<ScheduleDefinition>,
    pub detail_callout_links: Vec<DetailCalloutLink>,
    pub dangling_callout_refs: Vec<DanglingCalloutRef>,
    pub cross_sheet_contradictions: Vec<CrossSheetContradiction>,
    pub plan_tag_counts: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_files: Vec<FailedSheetFile>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
}

/// One text line of a sheet (TEXT, MTEXT line, attribute), sorted `y` desc, `x` asc, text.
#[derive(Debug, Clone)]
pub struct SheetText {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub height: f64,
    pub layer: String,
}

/// A circle of a sheet (candidate detail-callout bubble).
#[derive(Debug, Clone, Copy)]
pub struct SheetCircle {
    pub cx: f64,
    pub cy: f64,
    pub r: f64,
}

#[derive(Debug, Clone)]
struct ExtractedSheet {
    record: SheetRecord,
    texts: Vec<SheetText>,
    circles: Vec<SheetCircle>,
    native_tables: Vec<Vec<Vec<String>>>,
    insert_block_names: Vec<String>,
}

impl ExtractedSheet {
    fn facts(&self) -> SheetFacts<'_> {
        SheetFacts {
            drawing_no: &self.record.drawing_no,
            drawing_title: &self.record.drawing_title,
            role: &self.record.role,
            texts: &self.texts,
            circles: &self.circles,
            native_tables: &self.native_tables,
            insert_block_names: &self.insert_block_names,
        }
    }
}

/// An equipment tag paired with its rating on one sheet.
#[derive(Debug, Clone)]
pub struct EquipmentMention {
    pub tag: String,
    pub spec: String,
    pub normalized_spec: String,
    pub sheet_no: String,
    pub is_schedule_or_system: bool,
}

/// Structural facts of one sheet handed to the project lexicon hooks.
pub struct SheetFacts<'a> {
    pub drawing_no: &'a str,
    pub drawing_title: &'a str,
    pub role: &'a str,
    pub texts: &'a [SheetText],
    pub circles: &'a [SheetCircle],
    pub native_tables: &'a [Vec<Vec<String>>],
    pub insert_block_names: &'a [String],
}

/// `(detail_label, target_drawing_no, raw_text, location)` of one detail callout.
pub type DetailCallout = (String, String, String, [f64; 2]);

/// Lexicons and drafting-convention heuristics injected by the domain layer.
///
/// The sidecar itself holds no keyword list or regex; without registered hooks (or with
/// domain lexicons ablated) every sheet reduces to structure only: no drawing number or title
/// from text, discipline `"general"`, role `"unknown"`, and empty parameter, schedule,
/// equipment, callout, detail-label and plan-tag lists.
#[derive(Clone, Copy)]
pub struct ProjectLexiconHooks {
    /// `(drawing_no, drawing_title, scale)` read from sheet texts.
    pub title_metadata: fn(&[SheetText]) -> (String, String, Option<String>),
    /// Discipline from `(drawing_no, drawing_title)`.
    pub discipline: fn(&str, &str) -> String,
    /// Sheet role from `(drawing_title, texts, has_native_table)`.
    pub sheet_role: fn(&str, &[SheetText], bool) -> String,
    pub global_params: fn(&SheetFacts<'_>) -> Vec<GlobalDesignParam>,
    pub schedule_definitions: fn(&SheetFacts<'_>) -> Vec<ScheduleDefinition>,
    pub equipment_mentions: fn(&SheetFacts<'_>) -> Vec<EquipmentMention>,
    pub detail_callouts: fn(&SheetFacts<'_>) -> Vec<DetailCallout>,
    pub defined_detail_labels: fn(&SheetFacts<'_>) -> BTreeSet<String>,
    pub plan_door_window_tags: fn(&SheetFacts<'_>) -> Vec<String>,
}

static PROJECT_LEXICON_HOOKS: OnceLock<ProjectLexiconHooks> = OnceLock::new();

/// Register the project lexicon hooks (first registration wins).
pub fn register_project_lexicon_hooks(hooks: ProjectLexiconHooks) {
    let _ = PROJECT_LEXICON_HOOKS.set(hooks);
}

/// Registry boundary: `None` when no hooks are registered or domain lexicons are ablated.
fn project_lexicon() -> Option<&'static ProjectLexiconHooks> {
    if cad_kernel::domain_lexicons_disabled() {
        return None;
    }
    PROJECT_LEXICON_HOOKS.get()
}

fn sheet_discipline(drawing_no: &str, drawing_title: &str) -> String {
    project_lexicon().map_or_else(|| "general".to_string(), |h| (h.discipline)(drawing_no, drawing_title))
}

fn sheet_title_metadata(texts: &[SheetText]) -> (String, String, Option<String>) {
    project_lexicon().map_or_else(|| (String::new(), String::new(), None), |h| (h.title_metadata)(texts))
}

impl ProjectGraph {
    /// Load a full project recursively, reducing each document before opening the next.
    pub fn from_directory(dir: &Path) -> Result<Self, ProjectGraphError> {
        let mut cad_files: Vec<PathBuf> = Vec::new();
        let mut dst_files: Vec<PathBuf> = Vec::new();
        collect_project_files(dir, &mut cad_files, &mut dst_files)?;
        cad_files.sort();
        dst_files.sort();

        let canon_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let mut dst_meta: BTreeMap<String, (String, String)> = BTreeMap::new();
        let mut dst_sheets: Vec<SheetRecord> = Vec::new();
        for dst_path in &dst_files {
            let db = SheetSetDatabase::read(
                dst_path.to_str().ok_or_else(|| ProjectGraphError::DstParse {
                    path: dst_path.clone(),
                    message: "non-UTF-8 path".to_string(),
                })?,
            )
            .map_err(|e| ProjectGraphError::DstParse {
                path: dst_path.clone(),
                message: e.to_string(),
            })?;
            collect_dst_metadata(
                &db,
                Some(&canon_dir),
                &mut dst_meta,
                &mut dst_sheets,
                &mut cad_files,
            );
        }

        // Deduplicate cad_files preserving deterministic order.
        let mut seen_paths = BTreeSet::new();
        let mut unique_cad_files = Vec::new();
        for p in cad_files {
            let canon = p.canonicalize().unwrap_or_else(|_| p.clone());
            if seen_paths.insert(canon) {
                unique_cad_files.push(p);
            }
        }

        let mut sheets = Vec::new();
        let mut failed_files = Vec::new();
        for path in &unique_cad_files {
            if path.is_file() {
                match load_cad_document(path) {
                    Ok(doc) => {
                        sheets.push(SheetSummary::reduce(extract_sheet(
                            &path.to_string_lossy(),
                            &doc,
                            &dst_meta,
                        )));
                    }
                    Err(err) => {
                        failed_files.push(FailedSheetFile {
                            file_path: path.to_string_lossy().into_owned(),
                            error: err.to_string(),
                        });
                    }
                }
            }
        }
        let mut graph = join_summaries(sheets, &dst_sheets);
        if !failed_files.is_empty() {
            graph
                .degraded_reasons
                .push(format!("project_graph_failed_files({})", failed_files.len()));
            graph.degraded = true;
            graph.failed_files = failed_files;
        }
        Ok(graph)
    }

    /// Build a [`ProjectGraph`] starting from an Autodesk `.dst` sheet set file.
    pub fn from_dst(dst_path: &Path) -> Result<Self, ProjectGraphError> {
        let db = SheetSetDatabase::read(
            dst_path.to_str().ok_or_else(|| ProjectGraphError::DstParse {
                path: dst_path.to_path_buf(),
                message: "non-UTF-8 path".to_string(),
            })?,
        )
        .map_err(|e| ProjectGraphError::DstParse {
            path: dst_path.to_path_buf(),
            message: e.to_string(),
        })?;

        let parent = dst_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let dst_root = Some(parent.canonicalize().map_err(|e| ProjectGraphError::DstParse {
            path: dst_path.to_path_buf(),
            message: e.to_string(),
        })?);
        let mut dst_meta = BTreeMap::new();
        let mut dst_sheets = Vec::new();
        let mut cad_files = Vec::new();
        collect_dst_metadata(
            &db,
            dst_root.as_deref(),
            &mut dst_meta,
            &mut dst_sheets,
            &mut cad_files,
        );

        let mut sheets = Vec::new();
        let mut failed_files = Vec::new();
        for path in &cad_files {
            if path.is_file() {
                match load_cad_document(path) {
                    Ok(doc) => {
                        sheets.push(SheetSummary::reduce(extract_sheet(
                            &path.to_string_lossy(),
                            &doc,
                            &dst_meta,
                        )));
                    }
                    Err(err) => {
                        failed_files.push(FailedSheetFile {
                            file_path: path.to_string_lossy().into_owned(),
                            error: err.to_string(),
                        });
                    }
                }
            }
        }
        let mut graph = join_summaries(sheets, &dst_sheets);
        if !failed_files.is_empty() {
            graph
                .degraded_reasons
                .push(format!("project_graph_failed_files({})", failed_files.len()));
            graph.degraded = true;
            graph.failed_files = failed_files;
        }
        Ok(graph)
    }

    /// Build a [`ProjectGraph`] directly from in-memory `(file_path, &CadDocument)` pairs.
    pub fn from_documents(docs: &[(&str, &CadDocument)]) -> Self {
        build_graph_internal(docs, &BTreeMap::new(), &[])
    }

    /// Build a [`ProjectGraph`] combining an in-memory [`SheetSetDatabase`] and [`CadDocument`]s.
    pub fn from_dst_and_documents(
        dst: &SheetSetDatabase,
        docs: &[(&str, &CadDocument)],
    ) -> Self {
        let mut dst_meta = BTreeMap::new();
        let mut dst_sheets = Vec::new();
        let mut _ignored_files = Vec::new();
        collect_dst_metadata(dst, None, &mut dst_meta, &mut dst_sheets, &mut _ignored_files);
        build_graph_internal(docs, &dst_meta, &dst_sheets)
    }
}

const MAX_PROJECT_DIR_DEPTH: usize = 32;
const MAX_PROJECT_FILES: usize = 2_000;

fn collect_project_files(
    dir: &Path,
    cad_files: &mut Vec<PathBuf>,
    dst_files: &mut Vec<PathBuf>,
) -> Result<(), ProjectGraphError> {
    if !dir.is_dir() {
        return Err(ProjectGraphError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("not a directory: {}", dir.display()),
        )));
    }
    let canon_root = dir.canonicalize()?;
    let mut total_files = 0usize;
    let walker = walkdir::WalkDir::new(dir)
        .max_depth(MAX_PROJECT_DIR_DEPTH)
        .follow_links(false)
        .sort_by_file_name();
    for entry in walker.into_iter().filter_map(Result::ok) {
        if entry.path_is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        if total_files >= MAX_PROJECT_FILES {
            break;
        }
        let path = entry.into_path();
        // Defense-in-depth: ensure every collected file resolves inside `canon_root`.
        let Ok(canon_file) = path.canonicalize() else {
            continue;
        };
        if !canon_file.starts_with(&canon_root) {
            continue;
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let low = ext.to_ascii_lowercase();
            if low == "dwg" || low == "dxf" {
                cad_files.push(path);
                total_files += 1;
            } else if low == "dst" {
                dst_files.push(path);
                total_files += 1;
            }
        }
    }
    Ok(())
}

fn is_path_within_sandbox(path: &Path, sandbox_root: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    let Ok(canon) = path.canonicalize() else {
        return false;
    };
    canon.starts_with(sandbox_root)
}

fn collect_dst_metadata(
    db: &SheetSetDatabase,
    sandbox_root: Option<&Path>,
    dst_meta: &mut BTreeMap<String, (String, String)>,
    dst_sheets: &mut Vec<SheetRecord>,
    cad_files: &mut Vec<PathBuf>,
) {
    for sheet in db.sheets() {
        let number = sheet.prop("Number").unwrap_or("").trim().to_string();
        let title = sheet.prop("Title").unwrap_or("").trim().to_string();
        let resolved_file = sheet
            .named("Layout")
            .map(|r| db.resolve_file(r))
            .unwrap_or_default();
        if !resolved_file.is_empty() {
            let key = normalize_file_key(&resolved_file);
            dst_meta.insert(key, (number.clone(), title.clone()));
            let pb = PathBuf::from(&resolved_file);
            if pb.exists() {
                // Confine `.dst` file loading strictly inside sandbox_root (reject `..` & external paths).
                let allowed = match sandbox_root {
                    Some(root) => is_path_within_sandbox(&pb, root),
                    None => false,
                };
                if allowed {
                    cad_files.push(pb);
                }
            }
        }
        if !number.is_empty() || !title.is_empty() {
            dst_sheets.push(SheetRecord {
                discipline: sheet_discipline(&number, &title),
                drawing_no: number,
                drawing_title: title,
                scale: None,
                file_path: resolved_file,
                role: "dst_entry".to_string(),
                drawing_no_reason: None,
                drawing_no_source: None,
            });
        }
    }
}

fn load_cad_document(path: &Path) -> Result<CadDocument, ProjectGraphError> {
    const MAX_PROJECT_CAD_FILE_BYTES: u64 = 512 * 1024 * 1024;
    let file_len = std::fs::metadata(path)
        .map_err(ProjectGraphError::Io)?
        .len();
    if file_len > MAX_PROJECT_CAD_FILE_BYTES {
        return Err(ProjectGraphError::CadParse {
            path: path.to_path_buf(),
            message: format!("file exceeds 512 MiB safety limit ({file_len} bytes)"),
        });
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "dwg" {
        use std::io::Read;
        let mut hdr = [0u8; 32];
        let mut f = std::fs::File::open(path).map_err(ProjectGraphError::Io)?;
        let n = f.read(&mut hdr).map_err(ProjectGraphError::Io)?;
        let valid_magic = n >= 6
            && &hdr[0..4] == b"AC10"
            && hdr[4].is_ascii_digit()
            && hdr[5].is_ascii_digit();
        if !valid_magic {
            return Err(ProjectGraphError::CadParse {
                path: path.to_path_buf(),
                message: "invalid DWG header magic (expected AC10xx)".to_string(),
            });
        }
        let opts = DwgReadOptions::failsafe().with_max_decompressed_bytes(512 * 1024 * 1024);
        let mut reader =
            DwgReader::from_file_with_options(path, opts).map_err(|e| {
                ProjectGraphError::CadParse {
                    path: path.to_path_buf(),
                    message: e.to_string(),
                }
            })?;
        reader.read().map_err(|e| ProjectGraphError::CadParse {
            path: path.to_path_buf(),
            message: e.to_string(),
        })
    } else {
        // Reject non-DXF garbage before failsafe DXF reader silently yields an empty document (#4.14).
        let raw_head = {
            use std::io::Read;
            let mut f = std::fs::File::open(path).map_err(ProjectGraphError::Io)?;
            let mut buf = vec![0u8; 4096.min(file_len as usize)];
            let n = f.read(&mut buf).map_err(ProjectGraphError::Io)?;
            buf.truncate(n);
            buf
        };
        let is_binary_dxf = raw_head.starts_with(b"AutoCAD Binary DXF");
        let head_str = String::from_utf8_lossy(&raw_head);
        let has_dxf_section = head_str
            .lines()
            .any(|l| l.trim().eq_ignore_ascii_case("SECTION") || l.trim().eq_ignore_ascii_case("EOF"));
        if !is_binary_dxf && !has_dxf_section {
            return Err(ProjectGraphError::CadParse {
                path: path.to_path_buf(),
                message: "invalid DXF structure (missing SECTION/EOF header)".to_string(),
            });
        }
        let cfg = DxfReaderConfiguration {
            failsafe: true,
            ..Default::default()
        };
        let reader = DxfReader::from_file(path)
            .map_err(|e| ProjectGraphError::CadParse {
                path: path.to_path_buf(),
                message: e.to_string(),
            })?
            .with_configuration(cfg);
        reader.read().map_err(|e| ProjectGraphError::CadParse {
            path: path.to_path_buf(),
            message: e.to_string(),
        })
    }
}

fn normalize_file_key(path: &str) -> String {
    let path = Path::new(path);
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let key = canonical.to_string_lossy().replace('\\', "/");
    if cfg!(windows) { key.to_ascii_lowercase() } else { key }
}

/// Normalized drawing-number key (trimmed, upper-case, dashes unified, spaces removed).
pub fn normalize_sheet_no(raw: &str) -> String {
    raw.trim()
        .to_ascii_uppercase()
        .replace('—', "-")
        .replace('–', "-")
        .replace(' ', "")
}

fn strip_mtext_formatting(raw: &str) -> String {
    acadrust::entities::mtext_format::parse_mtext(raw, false)
        .to_plain_text()
        .replace('\u{00A0}', " ")
        .trim()
        .to_string()
}

struct SheetItems {
    texts: Vec<SheetText>,
    circles: Vec<SheetCircle>,
    native_tables: Vec<Vec<Vec<String>>>,
    insert_block_names: Vec<String>,
}

fn collect_sheet_items(doc: &CadDocument) -> SheetItems {
    let mut texts = Vec::new();
    let mut circles = Vec::new();
    let mut native_tables = Vec::new();
    let mut insert_block_names = Vec::new();

    let model_entities: Vec<&EntityType> = doc.model_space_entities().collect();
    let paper_entities: Vec<&EntityType> = if model_entities.is_empty() {
        doc.block_records
            .iter()
            .filter(|br| br.name.to_ascii_uppercase().starts_with("*PAPER_SPACE"))
            .flat_map(|br| doc.entities_in_block(&br.name))
            .collect()
    } else {
        Vec::new()
    };
    let sheet_entities: &[&EntityType] = if !model_entities.is_empty() {
        &model_entities
    } else {
        &paper_entities
    };

    for &entity in sheet_entities {
        match entity {
            EntityType::Text(t) => {
                let clean = t.value.trim().to_string();
                if !clean.is_empty() {
                    texts.push(SheetText {
                        text: clean,
                        x: t.insertion_point.x,
                        y: t.insertion_point.y,
                        height: t.height.abs(),
                        layer: t.common.layer.clone(),
                    });
                }
            }
            EntityType::MText(mt) => {
                let clean = strip_mtext_formatting(&mt.value);
                if !clean.is_empty() {
                    for (idx, line) in clean.lines().enumerate() {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            texts.push(SheetText {
                                text: trimmed.to_string(),
                                x: mt.insertion_point.x,
                                y: mt.insertion_point.y - (idx as f64) * mt.height.abs() * 1.4,
                                height: mt.height.abs(),
                                layer: mt.common.layer.clone(),
                            });
                        }
                    }
                }
            }
            EntityType::AttributeEntity(attr) => {
                let clean = attr.value.trim().to_string();
                if !clean.is_empty() {
                    texts.push(SheetText {
                        text: clean,
                        x: attr.insertion_point.x,
                        y: attr.insertion_point.y,
                        height: attr.height.abs(),
                        layer: attr.common.layer.clone(),
                    });
                }
            }
            other if cad_kernel::is_insert(other) => {
                if let Some(ins) = cad_kernel::as_insert(other) {
                    insert_block_names.push(ins.block_name.clone());
                    for attr in &ins.attributes {
                        let clean = attr.value.trim().to_string();
                        if !clean.is_empty() {
                            texts.push(SheetText {
                                text: clean,
                                x: attr.insertion_point.x,
                                y: attr.insertion_point.y,
                                height: attr.height.abs(),
                                layer: attr.common.layer.clone(),
                            });
                        }
                    }
                }
            }
            EntityType::Circle(c) => {
                if c.radius > 0.0 && c.radius.is_finite() {
                    circles.push(SheetCircle {
                        cx: c.center.x,
                        cy: c.center.y,
                        r: c.radius,
                    });
                }
            }
            EntityType::Table(tbl) => {
                let rcount = tbl.row_count();
                let ccount = tbl.column_count();
                if rcount > 0 && ccount > 0 {
                    let mut grid = Vec::with_capacity(rcount);
                    for r in 0..rcount {
                        let mut row = Vec::with_capacity(ccount);
                        for c in 0..ccount {
                            let val = tbl
                                .cell_text(r, c)
                                .map(strip_mtext_formatting)
                                .unwrap_or_default();
                            row.push(val);
                        }
                        grid.push(row);
                    }
                    native_tables.push(grid);
                }
            }
            _ => {}
        }
    }

    // Sort texts deterministically: y desc, x asc.
    texts.sort_by(|a, b| {
        b.y.total_cmp(&a.y)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.text.cmp(&b.text))
    });

    SheetItems {
        texts,
        circles,
        native_tables,
        insert_block_names,
    }
}

fn assemble_sheet(
    file_path: &str,
    drawing_no: String,
    drawing_title: String,
    scale: Option<String>,
    items: SheetItems,
) -> ExtractedSheet {
    let has_native_table = !items.native_tables.is_empty();
    let role = project_lexicon().map_or_else(
        || "unknown".to_string(),
        |h| (h.sheet_role)(&drawing_title, &items.texts, has_native_table),
    );
    let discipline = sheet_discipline(&drawing_no, &drawing_title);

    ExtractedSheet {
        record: SheetRecord {
            drawing_no,
            drawing_title,
            scale,
            file_path: file_path.to_string(),
            discipline,
            role,
            drawing_no_reason: None,
            drawing_no_source: None,
        },
        texts: items.texts,
        circles: items.circles,
        native_tables: items.native_tables,
        insert_block_names: items.insert_block_names,
    }
}

fn extract_sheet(
    file_path: &str,
    doc: &CadDocument,
    dst_meta: &BTreeMap<String, (String, String)>,
) -> ExtractedSheet {
    let items = collect_sheet_items(doc);
    let (mut drawing_no, mut drawing_title, scale) = sheet_title_metadata(&items.texts);

    if let Some((dst_no, dst_title)) = (!dst_meta.is_empty())
        .then(|| dst_meta.get(&normalize_file_key(file_path))).flatten() {
        if !dst_no.is_empty() {
            drawing_no = dst_no.clone();
        }
        if !dst_title.is_empty() {
            drawing_title = dst_title.clone();
        }
    }

    assemble_sheet(file_path, drawing_no, drawing_title, scale, items)
}

/// Facts needed by cross-sheet joins only. No CAD objects or full text arrays survive.
pub struct SheetSummary {
    record: SheetRecord,
    params: Vec<GlobalDesignParam>,
    schedules: Vec<ScheduleDefinition>,
    equipment: Vec<EquipmentMention>,
    labels: BTreeSet<String>,
    callouts: Vec<DetailCallout>,
    plan_tags: Vec<String>,
}

impl SheetSummary {
    pub fn from_document(path: &str, doc: &CadDocument) -> Self {
        Self::reduce(extract_sheet(path, doc, &BTreeMap::new()))
    }

    /// Reduce one document using orchestrator-injected authoritative metadata.
    ///
    /// The drawing number comes only from `meta`; when it is absent the record carries
    /// `drawing_no = ""` (JSON `null`) plus `meta.drawing_no_reason`, never a text-regex guess:
    /// the drawing number returned by the `title_metadata` hook is always discarded.
    pub fn from_document_with_meta(path: &str, doc: &CadDocument, meta: &SheetMeta) -> Self {
        let items = collect_sheet_items(doc);
        let (_hook_drawing_no, legacy_title, legacy_scale) = sheet_title_metadata(&items.texts);
        let drawing_no = meta
            .drawing_no
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let drawing_title = meta.drawing_title.clone().unwrap_or(legacy_title);
        let scale = meta.scale.clone().or(legacy_scale);
        let mut sheet = assemble_sheet(path, drawing_no, drawing_title, scale, items);
        if sheet.record.drawing_no.is_empty() {
            sheet.record.drawing_no_reason = meta.drawing_no_reason.clone();
        } else {
            sheet.record.drawing_no_source = meta.drawing_no_source.clone();
        }
        Self::reduce(sheet)
    }

    fn reduce(sheet: ExtractedSheet) -> Self {
        let Some(lex) = project_lexicon() else {
            return Self {
                record: sheet.record,
                params: Vec::new(),
                schedules: Vec::new(),
                equipment: Vec::new(),
                labels: BTreeSet::new(),
                callouts: Vec::new(),
                plan_tags: Vec::new(),
            };
        };
        let facts = sheet.facts();
        let params = (lex.global_params)(&facts);
        let schedules = if facts.role == "schedule" || !facts.native_tables.is_empty() {
            (lex.schedule_definitions)(&facts)
        } else {
            Vec::new()
        };
        let equipment = (lex.equipment_mentions)(&facts);
        let plan_tags = if matches!(facts.role, "schedule" | "general_notes") {
            Vec::new()
        } else {
            (lex.plan_door_window_tags)(&facts)
        };
        let labels = (lex.defined_detail_labels)(&facts);
        let callouts = (lex.detail_callouts)(&facts);
        Self { record: sheet.record, params, schedules, equipment, labels, callouts, plan_tags }
    }
}

impl ProjectGraph {
    pub fn from_summaries(sheets: Vec<SheetSummary>) -> Self {
        join_summaries(sheets, &[])
    }

    /// Join reduced sheets with `.dst` entries; entries whose drawing number matches a loaded
    /// sheet are not added twice.
    pub fn from_summaries_with_dst(sheets: Vec<SheetSummary>, dst_sheets: &[SheetRecord]) -> Self {
        join_summaries(sheets, dst_sheets)
    }
}

fn build_graph_internal(
    docs: &[(&str, &CadDocument)],
    dst_meta: &BTreeMap<String, (String, String)>,
    dst_sheets: &[SheetRecord],
) -> ProjectGraph {
    join_summaries(docs.iter()
        .map(|(path, doc)| SheetSummary::reduce(extract_sheet(path, doc, dst_meta)))
        .collect(), dst_sheets)
}

fn join_summaries(mut extracted: Vec<SheetSummary>, dst_sheets: &[SheetRecord]) -> ProjectGraph {
    // Deterministic ordering by drawing_no then file_path.
    extracted.sort_by(|a, b| {
        a.record
            .drawing_no
            .cmp(&b.record.drawing_no)
            .then_with(|| a.record.file_path.cmp(&b.record.file_path))
    });

    let mut graph = ProjectGraph::default();
    let mut sheet_by_norm_no: BTreeMap<String, usize> = BTreeMap::new();

    for (idx, sh) in extracted.iter().enumerate() {
        sheet_by_norm_no.insert(normalize_sheet_no(&sh.record.drawing_no), idx);
        graph.sheets.push(sh.record.clone());
    }
    // Include any .dst-only sheets that weren't loaded as documents.
    for ds in dst_sheets {
        let norm = normalize_sheet_no(&ds.drawing_no);
        if !norm.is_empty() && !sheet_by_norm_no.contains_key(&norm) {
            graph.sheets.push(ds.clone());
        }
    }

    let mut equipment_mentions = Vec::new();
    let mut detail_labels_by_sheet = BTreeMap::new();
    for sh in &mut extracted {
        graph.global_design_params.append(&mut sh.params);
        graph.schedule_definitions.append(&mut sh.schedules);
        equipment_mentions.append(&mut sh.equipment);
        detail_labels_by_sheet.insert(normalize_sheet_no(&sh.record.drawing_no), std::mem::take(&mut sh.labels));
    }

    for sh in &mut extracted {
        let callouts = std::mem::take(&mut sh.callouts);
        for (detail_label, target_no, raw_text, loc) in callouts {
            let norm_target = normalize_sheet_no(&target_no);
            // Ignore self-references where a detail title echoes its own sheet number.
            if norm_target == normalize_sheet_no(&sh.record.drawing_no) {
                continue;
            }
            let mut targets = graph.sheets.iter()
                .filter(|s| !norm_target.is_empty() && normalize_sheet_no(&s.drawing_no) == norm_target);
            let first = targets.next();
            let ambiguous = targets.next().is_some();
            let target_sheet = if ambiguous { None } else { first };

            let (resolved, target_file_path, target_detail_found) = match target_sheet {
                None => {
                    graph.dangling_callout_refs.push(DanglingCalloutRef {
                        source_sheet: sh.record.drawing_no.clone(),
                        detail_label: detail_label.clone(),
                        target_drawing_no: target_no.clone(),
                        reason: if ambiguous { "ambiguous_target_sheet" } else { "missing_target_sheet" }.to_string(),
                        raw_text: raw_text.clone(),
                        location: loc,
                    });
                    (false, None, false)
                }
                Some(ts) => {
                    // Only flag missing_target_detail when the target sheet defines parseable
                    // detail labels; otherwise a sheet-level callout (e.g. "3/A-102") resolves
                    // once its target sheet exists in the project.
                    let target_labels = detail_labels_by_sheet.get(&norm_target);
                    let has_defined_labels = target_labels.is_some_and(|set| !set.is_empty());
                    let has_detail = target_labels
                        .is_some_and(|set| set.contains(&detail_label.to_ascii_uppercase()));
                    let missing_detail = has_defined_labels && !has_detail;
                    if missing_detail {
                        graph.dangling_callout_refs.push(DanglingCalloutRef {
                            source_sheet: sh.record.drawing_no.clone(),
                            detail_label: detail_label.clone(),
                            target_drawing_no: target_no.clone(),
                            reason: "missing_target_detail".to_string(),
                            raw_text: raw_text.clone(),
                            location: loc,
                        });
                    }
                    (!missing_detail, Some(ts.file_path.clone()), has_detail)
                }
            };

            graph.detail_callout_links.push(DetailCalloutLink {
                source_sheet: sh.record.drawing_no.clone(),
                detail_label,
                target_drawing_no: target_no,
                raw_text,
                location: loc,
                resolved,
                target_file_path,
                target_detail_found,
            });
        }
    }

    // 4. Count Door/Window tags on plan sheets & detect Schedule vs Plan contradictions.
    let plan_sheets: Vec<&SheetSummary> = extracted
        .iter()
        .filter(|sh| sh.record.role != "schedule" && sh.record.role != "general_notes")
        .collect();
    let mut plan_tag_sheets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for sh in &plan_sheets {
        for tag in sh.plan_tags.iter().cloned() {
            *graph.plan_tag_counts.entry(tag.clone()).or_insert(0) += 1;
            plan_tag_sheets
                .entry(tag)
                .or_default()
                .insert(sh.record.drawing_no.clone());
        }
    }

    detect_schedule_vs_plan_contradictions(&mut graph, &plan_tag_sheets, !plan_sheets.is_empty());
    detect_equipment_contradictions(&mut graph, &equipment_mentions);

    graph
}

fn detect_schedule_vs_plan_contradictions(
    graph: &mut ProjectGraph,
    plan_tag_sheets: &BTreeMap<String, BTreeSet<String>>,
    has_plan_sheets: bool,
) {
    if !has_plan_sheets {
        return;
    }
    let door_win_schedules: BTreeMap<String, &ScheduleDefinition> = graph
        .schedule_definitions
        .iter()
        .filter(|d| d.kind == "door" || d.kind == "window")
        .map(|d| (d.tag.clone(), d))
        .collect();

    if door_win_schedules.is_empty() {
        return;
    }

    // 1. Check scheduled quantities against plan counts.
    for (tag, sched) in &door_win_schedules {
        let plan_count = graph.plan_tag_counts.get(tag).copied().unwrap_or(0);
        if let Some(sched_qty) = sched.quantity {
            if plan_count != sched_qty {
                let mut sheets = vec![sched.source_sheet.clone()];
                if let Some(ps) = plan_tag_sheets.get(tag) {
                    sheets.extend(ps.iter().cloned());
                }
                graph.cross_sheet_contradictions.push(CrossSheetContradiction {
                    kind: ContradictionKind::SchedulePlanCountMismatch,
                    tag: tag.clone(),
                    expected: format!("schedule_qty={sched_qty}"),
                    observed: format!("plan_count={plan_count}"),
                    source_sheets: sheets,
                    detail: format!(
                        "Tag {tag} appears {plan_count} time(s) on plan sheets, but schedule on {} lists quantity {sched_qty}",
                        sched.source_sheet
                    ),
                });
            }
        }
    }

    // 2. Check tags appearing on plan sheets that are completely omitted from the schedule.
    for (tag, count) in &graph.plan_tag_counts {
        if *count > 0 && !door_win_schedules.contains_key(tag) {
            let sheets: Vec<String> = plan_tag_sheets
                .get(tag)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            graph.cross_sheet_contradictions.push(CrossSheetContradiction {
                kind: ContradictionKind::ScheduleMissingTag,
                tag: tag.clone(),
                expected: "present_in_schedule".to_string(),
                observed: format!("missing_in_schedule (plan_count={count})"),
                source_sheets: sheets,
                detail: format!(
                    "Tag {tag} appears {count} time(s) on plan sheets but is missing from door/window schedule"
                ),
            });
        }
    }
}

fn detect_equipment_contradictions(
    graph: &mut ProjectGraph,
    mentions: &[EquipmentMention],
) {
    let mut by_tag: BTreeMap<String, Vec<&EquipmentMention>> = BTreeMap::new();
    for m in mentions {
        by_tag.entry(m.tag.clone()).or_default().push(m);
    }

    for (tag, items) in by_tag {
        let distinct_norms: BTreeSet<&str> =
            items.iter().map(|m| m.normalized_spec.as_str()).collect();
        if distinct_norms.len() <= 1 {
            continue;
        }
        // Prefer schedule/system sheet spec as "expected", and plan mention as "observed".
        let authoritative = items
            .iter()
            .find(|m| m.is_schedule_or_system)
            .copied()
            .unwrap_or(items[0]);
        for other in &items {
            if other.normalized_spec != authoritative.normalized_spec {
                let mut sheets = vec![authoritative.sheet_no.clone()];
                if other.sheet_no != authoritative.sheet_no {
                    sheets.push(other.sheet_no.clone());
                }
                graph.cross_sheet_contradictions.push(CrossSheetContradiction {
                    kind: ContradictionKind::EquipmentParameterMismatch,
                    tag: tag.clone(),
                    expected: authoritative.spec.clone(),
                    observed: other.spec.clone(),
                    source_sheets: sheets,
                    detail: format!(
                        "Equipment {tag} has spec '{}' on {} vs '{}' on {}",
                        authoritative.spec, authoritative.sheet_no, other.spec, other.sheet_no
                    ),
                });
                break;
            }
        }
    }
}
