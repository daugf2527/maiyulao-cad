//! Multi-sheet `ProjectIR` relational join & cross-drawing contradiction detector.
//!
//! Scans a directory of `.dwg`/`.dxf` drawings and/or an Autodesk `.dst` sheet set
//! (`acadrust::sheet_set::SheetSetDatabase`) to build a unified [`ProjectGraph`]:
//! - `sheets`: per-drawing metadata (`drawing_no`, `drawing_title`, `scale`, `file_path`, `discipline`)
//! - `global_design_params`: concrete grade, rebar grade, seismic grade, general tolerance from notes sheets
//! - `schedule_definitions`: door/window/equipment schedule specs & quantities
//! - `detail_callout_links` & `dangling_callout_refs`: detail index callouts (`3 / J-05`, `DETAIL 3 / A-201`)
//! - `cross_sheet_contradictions`: equipment/parameter mismatches & schedule-vs-plan count/omission mismatches

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use acadrust::sheet_set::SheetSetDatabase;
use acadrust::{
    CadDocument, DwgReadOptions, DwgReader, DxfReader, DxfReaderConfiguration, EntityType,
};
use regex::Regex;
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
            discipline: infer_discipline(drawing_no, drawing_title),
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
/// - `drawing_title` / `scale`: `None` keeps the sidecar's legacy extraction (title and scale only).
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

/// A project-wide engineering parameter extracted from General Notes / 设计总说明.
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

#[derive(Debug, Clone)]
struct TextItem {
    text: String,
    x: f64,
    y: f64,
    height: f64,
    #[allow(dead_code)]
    layer: String,
}

#[derive(Debug, Clone)]
struct CircleItem {
    cx: f64,
    cy: f64,
    r: f64,
}

#[derive(Debug, Clone)]
struct ExtractedSheet {
    record: SheetRecord,
    texts: Vec<TextItem>,
    circles: Vec<CircleItem>,
    native_tables: Vec<Vec<Vec<String>>>,
    insert_block_names: Vec<String>,
}

#[derive(Debug, Clone)]
struct EquipmentMention {
    tag: String,
    spec: String,
    normalized_spec: String,
    sheet_no: String,
    is_schedule_or_system: bool,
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
                discipline: infer_discipline(&number, &title),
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

fn normalize_sheet_no(raw: &str) -> String {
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
    texts: Vec<TextItem>,
    circles: Vec<CircleItem>,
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
                    texts.push(TextItem {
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
                            texts.push(TextItem {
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
                    texts.push(TextItem {
                        text: clean,
                        x: attr.insertion_point.x,
                        y: attr.insertion_point.y,
                        height: attr.height.abs(),
                        layer: attr.common.layer.clone(),
                    });
                }
            }
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                insert_block_names.push(ins.block_name.clone());
                for attr in &ins.attributes {
                    let clean = attr.value.trim().to_string();
                    if !clean.is_empty() {
                        texts.push(TextItem {
                            text: clean,
                            x: attr.insertion_point.x,
                            y: attr.insertion_point.y,
                            height: attr.height.abs(),
                            layer: attr.common.layer.clone(),
                        });
                    }
                }
            }
            EntityType::Circle(c) => {
                if c.radius > 0.0 && c.radius.is_finite() {
                    circles.push(CircleItem {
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
    let role = classify_sheet_role(&drawing_title, &items.texts, !items.native_tables.is_empty());
    let discipline = infer_discipline(&drawing_no, &drawing_title);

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
    let (mut drawing_no, mut drawing_title, scale) = extract_title_metadata(&items.texts);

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

fn extract_title_metadata(
    texts: &[TextItem],
) -> (String, String, Option<String>) {
    static RE_DWG_NO: OnceLock<Regex> = OnceLock::new();
    static RE_TITLE: OnceLock<Regex> = OnceLock::new();
    static RE_SCALE: OnceLock<Regex> = OnceLock::new();

    let re_no = RE_DWG_NO.get_or_init(|| {
        Regex::new(r"(?i)^(?:图\s*号|DWG\.?\s*NO\.?|DRAWING\s*NO\.?|SHEET\s*NO\.?)\s*[:：=]?\s*([A-Za-z0-9\u4e00-\u9fff][A-Za-z0-9\u4e00-\u9fff._-]{0,24})")
            .expect("valid regex")
    });
    let re_title = RE_TITLE.get_or_init(|| {
        Regex::new(r"(?i)^(?:图\s*名|DRAWING\s*TITLE|SHEET\s*TITLE|TITLE)\s*[:：=]\s*(.+)")
            .expect("valid regex")
    });
    let re_scale = RE_SCALE.get_or_init(|| {
        Regex::new(r"(?i)^(?:比\s*例|SCALE)\s*[:：=]?\s*\b(1\s*:\s*\d+(?:\.\d+)?|\d+\s*:\s*1)\b")
            .expect("valid regex")
    });

    let mut drawing_no: Option<String> = None;
    let mut drawing_title: Option<String> = None;
    let mut scale: Option<String> = None;

    for (idx, item) in texts.iter().enumerate() {
        let s = item.text.trim();
        if drawing_no.is_none() {
            if let Some(cap) = re_no.captures(s) {
                let val = cap[1].trim();
                if !val.is_empty() && !is_label_keyword(val) {
                    drawing_no = Some(val.to_string());
                }
            } else if is_dwg_no_label(s) {
                if let Some(adj) = find_right_or_below_value(texts, idx) {
                    drawing_no = Some(adj);
                }
            }
        }
        if drawing_title.is_none() {
            if let Some(cap) = re_title.captures(s) {
                let val = cap[1].trim();
                if !val.is_empty() {
                    drawing_title = Some(val.to_string());
                }
            } else if is_title_label(s) {
                if let Some(adj) = find_right_or_below_value(texts, idx) {
                    drawing_title = Some(adj);
                }
            }
        }
        if scale.is_none() {
            if let Some(cap) = re_scale.captures(s) {
                scale = Some(cap[1].replace(' ', ""));
            }
        }
    }

    (drawing_no.unwrap_or_default(), drawing_title.unwrap_or_default(), scale)
}

fn is_dwg_no_label(s: &str) -> bool {
    let up = s.trim().trim_end_matches([':', '：']).to_ascii_uppercase();
    matches!(
        up.as_str(),
        "图号" | "图 号" | "DWG NO" | "DWG NO." | "DRAWING NO" | "DRAWING NO." | "SHEET NO"
    )
}

fn is_title_label(s: &str) -> bool {
    let up = s.trim().trim_end_matches([':', '：']).to_ascii_uppercase();
    matches!(
        up.as_str(),
        "图名" | "图 名" | "图纸名称" | "TITLE" | "DRAWING TITLE" | "SHEET TITLE"
    )
}

fn is_label_keyword(s: &str) -> bool {
    is_dwg_no_label(s) || is_title_label(s) || matches!(s.trim(), "比例" | "SCALE" | "日期" | "DATE")
}

fn find_right_or_below_value(texts: &[TextItem], label_idx: usize) -> Option<String> {
    let lbl = &texts[label_idx];
    let h = lbl.height;
    if !h.is_finite() || h <= 0.0 { return None; }
    // Prefer same-row text to the right, then directly below.
    let right = texts
        .iter()
        .enumerate()
        .filter(|(i, t)| {
            *i != label_idx
                && (t.y - lbl.y).abs() <= h * 1.5
                && t.x > lbl.x
                && (t.x - lbl.x) <= h * 40.0
        })
        .min_by(|a, b| a.1.x.total_cmp(&b.1.x));
    if let Some((_, t)) = right {
        return (!is_label_keyword(&t.text)).then(|| t.text.clone());
    }
    let below = texts
        .iter()
        .enumerate()
        .filter(|(i, t)| {
            *i != label_idx
                && (t.x - lbl.x).abs() <= h * 8.0
                && t.y < lbl.y
                && (lbl.y - t.y) <= h * 4.0
        })
        .max_by(|a, b| a.1.y.total_cmp(&b.1.y));
    below.filter(|(_, t)| !is_label_keyword(&t.text)).map(|(_, t)| t.text.clone())
}

fn infer_discipline(drawing_no: &str, title: &str) -> String {
    let up = drawing_no.to_ascii_uppercase();
    if up.starts_with("A-") || up.starts_with("J-") || up.starts_with("建") || title.contains("建筑")
    {
        "architecture".to_string()
    } else if up.starts_with("S-") || up.starts_with("G-") || up.starts_with("结") || title.contains("结构")
    {
        "structure".to_string()
    } else if up.starts_with("E-") || up.starts_with("电") || title.contains("电气") || title.contains("配电")
    {
        "electrical".to_string()
    } else if up.starts_with("M-") || up.starts_with("暖") || title.contains("暖通") {
        "hvac".to_string()
    } else if up.starts_with("P-") || up.starts_with("水") || title.contains("给排水") {
        "plumbing".to_string()
    } else {
        "general".to_string()
    }
}

fn classify_sheet_role(title: &str, texts: &[TextItem], has_native_table: bool) -> String {
    let title_up = title.to_ascii_uppercase();
    let mut joined = title_up.clone();
    for t in texts.iter().take(40) {
        joined.push(' ');
        joined.push_str(&t.text.to_ascii_uppercase());
    }
    let has_schedule_kw = |s: &str| {
        s.contains("门窗表")
            || s.contains("DOOR SCHEDULE")
            || s.contains("WINDOW SCHEDULE")
            || s.contains("设备表")
            || s.contains("EQUIPMENT SCHEDULE")
            || s.contains("材料表")
            || s.contains("SCHEDULE")
            || s.contains("系统图")
            || s.contains("SYSTEM DIAGRAM")
    };
    if joined.contains("设计总说明") || joined.contains("GENERAL NOTES") || joined.contains("总说明")
    {
        "general_notes".to_string()
    } else if has_schedule_kw(&title_up) {
        "schedule".to_string()
    } else if joined.contains("平面") || joined.contains("PLAN") || joined.contains("LAYOUT") {
        "plan".to_string()
    } else if joined.contains("详图") || joined.contains("大样") || joined.contains("DETAIL") {
        "detail".to_string()
    } else if has_native_table || has_schedule_kw(&joined) {
        "schedule".to_string()
    } else {
        "unknown".to_string()
    }
}

/// Facts needed by cross-sheet joins only. No CAD objects or full text arrays survive.
pub struct SheetSummary {
    record: SheetRecord,
    params: Vec<GlobalDesignParam>,
    schedules: Vec<ScheduleDefinition>,
    equipment: Vec<EquipmentMention>,
    labels: BTreeSet<String>,
    callouts: Vec<(String, String, String, [f64; 2])>,
    plan_tags: Vec<String>,
}

impl SheetSummary {
    pub fn from_document(path: &str, doc: &CadDocument) -> Self {
        Self::reduce(extract_sheet(path, doc, &BTreeMap::new()))
    }

    /// Reduce one document using orchestrator-injected authoritative metadata.
    ///
    /// The drawing number comes only from `meta`; when it is absent the record carries
    /// `drawing_no = ""` (JSON `null`) plus `meta.drawing_no_reason`, never a text-regex guess.
    pub fn from_document_with_meta(path: &str, doc: &CadDocument, meta: &SheetMeta) -> Self {
        let items = collect_sheet_items(doc);
        let (_regex_drawing_no, legacy_title, legacy_scale) = extract_title_metadata(&items.texts);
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
        let mut params = Vec::new();
        let mut schedules = Vec::new();
        let mut equipment = Vec::new();
        extract_global_params(&sheet, &mut params);
        if sheet.record.role == "schedule" || !sheet.native_tables.is_empty() {
            extract_schedule_definitions(&sheet, &mut schedules);
        }
        extract_equipment_mentions(&sheet, &mut equipment);
        let plan_tags = if matches!(sheet.record.role.as_str(), "schedule" | "general_notes") {
            Vec::new()
        } else {
            extract_plan_door_window_tags(&sheet)
        };
        Self {
            labels: collect_defined_detail_labels(&sheet),
            callouts: extract_detail_callouts(&sheet),
            record: sheet.record, params, schedules, equipment, plan_tags,
        }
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
                    let has_detail = detail_labels_by_sheet
                        .get(&norm_target)
                        .is_some_and(|set| set.contains(&detail_label.to_ascii_uppercase()));
                    if !has_detail {
                        graph.dangling_callout_refs.push(DanglingCalloutRef {
                            source_sheet: sh.record.drawing_no.clone(),
                            detail_label: detail_label.clone(),
                            target_drawing_no: target_no.clone(),
                            reason: "missing_target_detail".to_string(),
                            raw_text: raw_text.clone(),
                            location: loc,
                        });
                    }
                    (has_detail, Some(ts.file_path.clone()), has_detail)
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

fn extract_global_params(sh: &ExtractedSheet, out: &mut Vec<GlobalDesignParam>) {
    static RE_CONCRETE: OnceLock<Regex> = OnceLock::new();
    static RE_REBAR: OnceLock<Regex> = OnceLock::new();
    static RE_SEISMIC_ZH: OnceLock<Regex> = OnceLock::new();
    static RE_SEISMIC_EN: OnceLock<Regex> = OnceLock::new();
    static RE_TOL: OnceLock<Regex> = OnceLock::new();

    let re_concrete = RE_CONCRETE.get_or_init(|| {
        Regex::new(r"\b(C(?:15|20|25|30|35|40|45|50|55|60|65|70|75|80))\b").expect("valid regex")
    });
    let re_rebar = RE_REBAR.get_or_init(|| {
        Regex::new(r"\b(HPB300|HRB335|HRB400E?|HRB500E?|CRB550|CRB600H)\b").expect("valid regex")
    });
    let re_seismic_zh = RE_SEISMIC_ZH.get_or_init(|| {
        Regex::new(r"抗震等级[：:\s为]*([特一二三四]级)").expect("valid regex")
    });
    let re_seismic_en = RE_SEISMIC_EN.get_or_init(|| {
        Regex::new(r"(?i)SEISMIC\s+(?:DESIGN\s+)?(?:GRADE|CATEGORY|CLASS)\s*[:=]?\s*([A-E1-4]+)")
            .expect("valid regex")
    });
    let re_tol = RE_TOL.get_or_init(|| {
        Regex::new(r"(?i)\b(GB/T\s*1804-[fmcv]|ISO\s*2768-[fmcv][HKL]?)\b").expect("valid regex")
    });

    let is_notes_sheet = sh.record.role == "general_notes";
    let mut seen = BTreeSet::new();

    for item in &sh.texts {
        let s = &item.text;
        let has_notes_cue = is_notes_sheet
            || s.contains("混凝土")
            || s.contains("CONCRETE")
            || s.contains("钢筋")
            || s.contains("REBAR")
            || s.contains("抗震")
            || s.contains("SEISMIC")
            || s.contains("未注公差")
            || s.contains("TOLERANCE");
        if !has_notes_cue {
            continue;
        }
        for cap in re_concrete.captures_iter(s) {
            // Avoid mistaking window tag C15xx / C20xx for concrete strength unless concrete context present.
            if is_notes_sheet || s.contains("混凝土") || s.contains("砼") || s.contains("CONCRETE") {
                let val = cap[1].to_string();
                if seen.insert(("concrete_grade".to_string(), val.clone())) {
                    out.push(GlobalDesignParam {
                        category: "concrete_grade".to_string(),
                        name: "concrete_strength".to_string(),
                        value: val,
                        source_sheet: sh.record.drawing_no.clone(),
                        raw_text: s.clone(),
                    });
                }
            }
        }
        for cap in re_rebar.captures_iter(s) {
            let val = cap[1].to_string();
            if seen.insert(("rebar_grade".to_string(), val.clone())) {
                out.push(GlobalDesignParam {
                    category: "rebar_grade".to_string(),
                    name: "rebar_grade".to_string(),
                    value: val,
                    source_sheet: sh.record.drawing_no.clone(),
                    raw_text: s.clone(),
                });
            }
        }
        if let Some(cap) = re_seismic_zh.captures(s) {
            let val = cap[1].to_string();
            if seen.insert(("seismic_grade".to_string(), val.clone())) {
                out.push(GlobalDesignParam {
                    category: "seismic_grade".to_string(),
                    name: "seismic_grade".to_string(),
                    value: val,
                    source_sheet: sh.record.drawing_no.clone(),
                    raw_text: s.clone(),
                });
            }
        }
        if let Some(cap) = re_seismic_en.captures(s) {
            let val = cap[1].to_string();
            if seen.insert(("seismic_grade".to_string(), val.clone())) {
                out.push(GlobalDesignParam {
                    category: "seismic_grade".to_string(),
                    name: "seismic_grade".to_string(),
                    value: val,
                    source_sheet: sh.record.drawing_no.clone(),
                    raw_text: s.clone(),
                });
            }
        }
        for cap in re_tol.captures_iter(s) {
            let val = cap[1].replace(' ', "");
            if seen.insert(("general_tolerance".to_string(), val.clone())) {
                out.push(GlobalDesignParam {
                    category: "general_tolerance".to_string(),
                    name: "general_tolerance".to_string(),
                    value: val,
                    source_sheet: sh.record.drawing_no.clone(),
                    raw_text: s.clone(),
                });
            }
        }
    }
}

#[test]
fn schedule_rows_follow_text_height() {
    for scale in [1.0, 0.001, 1.0 / 25.4] {
        let cells = [(0., 8.), (20., 8.), (0., 7.), (20., 7.)].map(|(x, y)| TextItem {
            text: String::new(),
            x: x * scale,
            y: y * scale,
            height: scale,
            layer: String::new(),
        });
        let rows = group_texts_into_rows(&cells);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.len() == 2));
    }
}

fn group_texts_into_rows(texts: &[TextItem]) -> Vec<Vec<&TextItem>> {
    let mut heights: Vec<f64> = texts
        .iter()
        .map(|t| t.height)
        .filter(|h| h.is_finite() && *h > 0.0)
        .collect();
    heights.sort_by(|a, b| a.total_cmp(b));
    let median_height = if heights.is_empty() {
        2.0
    } else {
        heights[heights.len() / 2]
    };
    let max_x_gap = 25.0 * median_height;

    let mut rows: Vec<Vec<&TextItem>> = Vec::new();
    for item in texts {
        let tol = item.height.abs().max(median_height * 0.5) * 0.75;
        if let Some(row) = rows
            .iter_mut()
            .find(|r| (r[0].y - item.y).abs() <= tol)
        {
            row.push(item);
        } else {
            rows.push(vec![item]);
        }
    }

    let mut split_rows: Vec<Vec<&TextItem>> = Vec::with_capacity(rows.len());
    for mut row in rows {
        row.sort_by(|a, b| a.x.total_cmp(&b.x));
        let mut cur: Vec<&TextItem> = Vec::new();
        for item in row {
            if let Some(prev) = cur.last() {
                if item.x - prev.x > max_x_gap {
                    split_rows.push(cur);
                    cur = Vec::new();
                }
            }
            cur.push(item);
        }
        if !cur.is_empty() {
            split_rows.push(cur);
        }
    }
    split_rows
}

fn extract_schedule_definitions(sh: &ExtractedSheet, out: &mut Vec<ScheduleDefinition>) {
    let mut row_strings: Vec<Vec<String>> = Vec::new();
    for tbl in &sh.native_tables {
        for r in tbl {
            row_strings.push(r.clone());
        }
    }
    if sh.record.role == "schedule" {
        for row in group_texts_into_rows(&sh.texts) {
            row_strings.push(row.iter().map(|t| t.text.clone()).collect());
        }
    }

    static RE_DOOR_WIN: OnceLock<Regex> = OnceLock::new();
    static RE_EQUIP_TAG: OnceLock<Regex> = OnceLock::new();
    static RE_DIM_PAIR: OnceLock<Regex> = OnceLock::new();
    static RE_FIRE: OnceLock<Regex> = OnceLock::new();
    static RE_RATING: OnceLock<Regex> = OnceLock::new();
    static RE_QTY_LABELED: OnceLock<Regex> = OnceLock::new();

    let re_dw = RE_DOOR_WIN.get_or_init(|| {
        Regex::new(r"^(FM|M|C|GM|LM|ML|MC|D-|W-)(\d{2,4}[A-Za-z]?)$").expect("valid regex")
    });
    let re_eq = RE_EQUIP_TAG.get_or_init(|| {
        Regex::new(r"\b(\d+#[A-Za-z]{1,4}|[A-Za-z]{1,4}-\d{2,4}[A-Za-z]?)\b").expect("valid regex")
    });
    let re_dim = RE_DIM_PAIR.get_or_init(|| {
        Regex::new(r"\b(\d{3,4})\s*[xX×*]\s*(\d{3,4})\b").expect("valid regex")
    });
    let re_fire = RE_FIRE.get_or_init(|| {
        Regex::new(r"(甲级|乙级|丙级|\d+(?:\.\d+)?\s*(?:HR|H|MIN))").expect("valid regex")
    });
    let re_rating = RE_RATING.get_or_init(|| {
        Regex::new(r"(?i)\b(\d+(?:\.\d+)?\s*(?:kVA|kW|MVA|MW|A|kV|V|m3/h|kPa|HP|RT|DN\d+))\b")
            .expect("valid regex")
    });
    let re_qty_lbl = RE_QTY_LABELED.get_or_init(|| {
        Regex::new(r"(?i)(?:数量|QTY|COUNT|TOTAL|共)\s*[:：=]?\s*(\d+)").expect("valid regex")
    });

    let mut seen_tags = BTreeSet::new();
    let mut header_qty_col: Option<usize> = None;

    for row in &row_strings {
        if row.is_empty() {
            continue;
        }
        // Detect header column index for quantity if present.
        for (cidx, cell) in row.iter().enumerate() {
            let up = cell.trim().to_ascii_uppercase();
            if up.contains("数量") || up == "QTY" || up == "QUANTITY" || up == "COUNT" || up == "TOTAL" {
                header_qty_col = Some(cidx);
            }
        }

        let joined = row.join(" ");
        // Check first cell or token for door/window schedule tag.
        let first_token = row[0].split_whitespace().next().unwrap_or("").trim();
        if let Some(cap) = re_dw.captures(first_token) {
            let tag = first_token.to_ascii_uppercase();
            let prefix = cap[1].to_ascii_uppercase();
            let digits = &cap[2];
            let kind = if prefix.starts_with('C') || prefix.starts_with("W-") {
                "window"
            } else {
                "door"
            };
            let (mut width_mm, mut height_mm) = re_dim
                .captures(&joined)
                .map(|c| (c[1].parse::<f64>().ok(), c[2].parse::<f64>().ok()))
                .unwrap_or((None, None));
            if width_mm.is_none() && height_mm.is_none() {
                // Parse standard 4-digit Chinese door/window code e.g. M1021 -> 1000 x 2100.
                let pure_digits: String = digits.chars().take_while(|c| c.is_ascii_digit()).collect();
                if pure_digits.len() == 4 {
                    if let (Ok(w), Ok(h)) = (
                        pure_digits[0..2].parse::<f64>(),
                        pure_digits[2..4].parse::<f64>(),
                    ) {
                        width_mm = Some(w * 100.0);
                        height_mm = Some(h * 100.0);
                    }
                }
            }
            // Also check separate numeric width/height cells (e.g., ["M1021", "1000", "2100", "4", "乙级"])
            let numeric_cells: Vec<(usize, f64)> = row
                .iter()
                .enumerate()
                .skip(1)
                .filter_map(|(i, c)| c.trim().parse::<f64>().ok().map(|v| (i, v)))
                .collect();
            if width_mm.is_none() && numeric_cells.len() >= 2 {
                if numeric_cells[0].1 >= 300.0 && numeric_cells[1].1 >= 300.0 {
                    width_mm = Some(numeric_cells[0].1);
                    height_mm = Some(numeric_cells[1].1);
                }
            }

            let fire_rating = re_fire.captures(&joined).map(|c| c[1].to_string());
            let mut quantity = re_qty_lbl
                .captures(&joined)
                .and_then(|c| c[1].parse::<usize>().ok());
            if quantity.is_none() {
                if let Some(qcol) = header_qty_col {
                    if let Some(cell) = row.get(qcol) {
                        quantity = cell.trim().parse::<usize>().ok();
                    }
                }
            }
            if quantity.is_none() {
                // Only infer quantity from a trailing integer cell when no explicit header column was
                // found, skipping column 0 (row index / tag) and cells already consumed as width/height.
                if let Some((col_idx, val)) = numeric_cells.last() {
                    let is_dim_val = width_mm.is_some_and(|w| (w - *val).abs() < 1e-6)
                        || height_mm.is_some_and(|h| (h - *val).abs() < 1e-6);
                    if *col_idx >= 2
                        && !is_dim_val
                        && *val >= 1.0
                        && *val < 300.0
                        && (val.fract() == 0.0)
                    {
                        quantity = Some(*val as usize);
                    }
                }
            }

            if seen_tags.insert(tag.clone()) {
                let mut attrs = BTreeMap::new();
                if let Some(fr) = &fire_rating {
                    attrs.insert("fire_rating".to_string(), fr.clone());
                }
                if let Some(q) = quantity {
                    attrs.insert("quantity".to_string(), q.to_string());
                }
                out.push(ScheduleDefinition {
                    tag,
                    kind: kind.to_string(),
                    spec: joined.clone(),
                    width_mm,
                    height_mm,
                    fire_rating,
                    quantity,
                    source_sheet: sh.record.drawing_no.clone(),
                    attributes: attrs,
                });
            }
            continue;
        }

        // Equipment schedule row: contains an equipment tag and an electrical/mechanical rating.
        if let (Some(tag_cap), Some(rat_cap)) = (re_eq.captures(&joined), re_rating.captures(&joined))
        {
            let tag = tag_cap[1].to_ascii_uppercase();
            // Exclude drawing numbers like A-201 / J-05 when no equipment rating is paired properly
            if is_probable_equipment_tag(&tag) && seen_tags.insert(tag.clone()) {
                let spec = rat_cap[1].replace(' ', "");
                let quantity = re_qty_lbl
                    .captures(&joined)
                    .and_then(|c| c[1].parse::<usize>().ok());
                let mut attrs = BTreeMap::new();
                attrs.insert("rating".to_string(), spec.clone());
                out.push(ScheduleDefinition {
                    tag,
                    kind: "equipment".to_string(),
                    spec,
                    width_mm: None,
                    height_mm: None,
                    fire_rating: None,
                    quantity,
                    source_sheet: sh.record.drawing_no.clone(),
                    attributes: attrs,
                });
            }
        }
    }
}

fn is_probable_equipment_tag(tag: &str) -> bool {
    if tag.contains('#') {
        return true;
    }
    if let Some((prefix, _)) = tag.split_once('-') {
        matches!(
            prefix,
            "T" | "TR" | "P" | "AHU" | "FCU" | "G" | "GEN" | "CH" | "CT" | "B" | "M" | "V" | "EQ" | "UPS" | "AT" | "AL" | "AP"
        )
    } else {
        false
    }
}

fn extract_equipment_mentions(sh: &ExtractedSheet, out: &mut Vec<EquipmentMention>) {
    static RE_EQ_SPEC: OnceLock<Regex> = OnceLock::new();
    let re = RE_EQ_SPEC.get_or_init(|| {
        Regex::new(r"(?i)\b(\d+#[A-Za-z]{1,4}|[A-Za-z]{1,4}-\d{2,4}[A-Za-z]?)\b[^0-9A-Za-z\n]{0,12}(\d+(?:\.\d+)?\s*(?:kVA|kW|MVA|MW|kV|A|HP|RT|m3/h|kPa))")
            .expect("valid regex")
    });
    let is_sched = sh.record.role == "schedule";

    let mut row_texts: Vec<String> = sh.texts.iter().map(|t| t.text.clone()).collect();
    for row in group_texts_into_rows(&sh.texts) {
        if row.len() >= 2 {
            row_texts.push(row.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" "));
        }
    }
    for tbl in &sh.native_tables {
        for r in tbl {
            row_texts.push(r.join(" "));
        }
    }

    let mut seen_on_sheet = BTreeSet::new();
    for line in row_texts {
        for cap in re.captures_iter(&line) {
            let tag = cap[1].to_ascii_uppercase();
            if !is_probable_equipment_tag(&tag) {
                continue;
            }
            let spec = cap[2].trim().to_string();
            let norm = spec.replace(' ', "").to_ascii_lowercase();
            if seen_on_sheet.insert((tag.clone(), norm.clone())) {
                out.push(EquipmentMention {
                    tag,
                    spec,
                    normalized_spec: norm,
                    sheet_no: sh.record.drawing_no.clone(),
                    is_schedule_or_system: is_sched,
                });
            }
        }
    }
}

fn extract_detail_callouts(sh: &ExtractedSheet) -> Vec<(String, String, String, [f64; 2])> {
    static RE_INLINE_DETAIL: OnceLock<Regex> = OnceLock::new();
    let re_inline = RE_INLINE_DETAIL.get_or_init(|| {
        Regex::new(r"(?i)(?:DETAIL|详图|节点|大样)\s*([A-Za-z0-9]+)\s*/\s*([A-Za-z\u4e00-\u9fff]{1,4}-\d{1,4}[A-Za-z]?)")
            .expect("valid regex")
    });
    static RE_BARE_FRAC: OnceLock<Regex> = OnceLock::new();
    let re_bare = RE_BARE_FRAC.get_or_init(|| {
        Regex::new(r"^\s*([A-Za-z0-9]{1,3})\s*/\s*([A-Za-z\u4e00-\u9fff]{1,4}-\d{1,4}[A-Za-z]?)\s*$")
            .expect("valid regex")
    });

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    // 1. Inline callout text: "DETAIL 3 / A-201", "详图 3/J-05", "3 / J-05".
    for t in &sh.texts {
        if let Some(cap) = re_inline.captures(&t.text) {
            let lbl = cap[1].trim().to_string();
            let tgt = cap[2].trim().to_string();
            let key = (lbl.to_ascii_uppercase(), normalize_sheet_no(&tgt));
            if seen.insert(key) {
                out.push((lbl, tgt, t.text.clone(), [t.x, t.y]));
            }
        } else if let Some(cap) = re_bare.captures(&t.text) {
            let lbl = cap[1].trim().to_string();
            let tgt = cap[2].trim().to_string();
            let key = (lbl.to_ascii_uppercase(), normalize_sheet_no(&tgt));
            if seen.insert(key) {
                out.push((lbl, tgt, t.text.clone(), [t.x, t.y]));
            }
        }
    }

    // 2. Graphical callout bubble: a Circle enclosing a numerator (detail label) above a denominator (sheet no).
    static RE_SHEET_NO: OnceLock<Regex> = OnceLock::new();
    let re_sheet = RE_SHEET_NO.get_or_init(|| {
        Regex::new(r"^[A-Za-z\u4e00-\u9fff]{1,4}-\d{1,4}[A-Za-z]?$").expect("valid regex")
    });
    static RE_DETAIL_NUM: OnceLock<Regex> = OnceLock::new();
    let re_num = RE_DETAIL_NUM.get_or_init(|| Regex::new(r"^[A-Za-z0-9]{1,3}$").expect("valid regex"));

    for c in &sh.circles {
        let inside: Vec<&TextItem> = sh
            .texts
            .iter()
            .filter(|t| {
                let dx = t.x - c.cx;
                let dy = t.y - c.cy;
                (dx * dx + dy * dy).sqrt() <= c.r * 1.15
            })
            .collect();
        if inside.len() >= 2 {
            // Sort top-to-bottom.
            let mut sorted = inside;
            sorted.sort_by(|a, b| b.y.total_cmp(&a.y));
            let top = sorted[0].text.trim();
            let bot = sorted[sorted.len() - 1].text.trim();
            if re_num.is_match(top) && re_sheet.is_match(bot) && (sorted[0].y - sorted[sorted.len() - 1].y) > 0.0 {
                let key = (top.to_ascii_uppercase(), normalize_sheet_no(bot));
                if seen.insert(key) {
                    out.push((
                        top.to_string(),
                        bot.to_string(),
                        format!("{top} / {bot}"),
                        [c.cx, c.cy],
                    ));
                }
            }
        }
    }

    out
}

fn collect_defined_detail_labels(sh: &ExtractedSheet) -> BTreeSet<String> {
    static RE_DEF: OnceLock<Regex> = OnceLock::new();
    let re_def = RE_DEF.get_or_init(|| {
        Regex::new(r"(?i)(?:DETAIL|详图|节点|大样)\s*#?\s*([A-Za-z0-9]{1,3})\b|\b([A-Za-z0-9]{1,3})\s*号(?:详图|节点|大样)")
            .expect("valid regex")
    });
    let mut labels = BTreeSet::new();
    for t in &sh.texts {
        for cap in re_def.captures_iter(&t.text) {
            if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
                labels.insert(m.as_str().to_ascii_uppercase());
            }
        }
    }
    // Also detect detail number inside a circle on detail sheets (where bottom text is "-" or empty).
    if sh.record.role == "detail" {
        for c in &sh.circles {
            for t in &sh.texts {
                let dx = t.x - c.cx;
                let dy = t.y - c.cy;
                if (dx * dx + dy * dy).sqrt() <= c.r * 1.1 {
                    let s = t.text.trim();
                    if !s.is_empty() && s.len() <= 3 && s.chars().all(|ch| ch.is_ascii_alphanumeric()) {
                        labels.insert(s.to_ascii_uppercase());
                    }
                }
            }
        }
    }
    labels
}

fn extract_plan_door_window_tags(sh: &ExtractedSheet) -> Vec<String> {
    static RE_TAG: OnceLock<Regex> = OnceLock::new();
    let re_tag = RE_TAG.get_or_init(|| {
        Regex::new(r"\b(FM\d{4}[A-Za-z]?|M\d{4}[A-Za-z]?|C\d{4}[A-Za-z]?|GM\d{4}[A-Za-z]?|D-\d{2,4}[A-Za-z]?|W-\d{2,4}[A-Za-z]?)\b")
            .expect("valid regex")
    });
    let mut tags = Vec::new();
    for t in &sh.texts {
        for cap in re_tag.captures_iter(&t.text) {
            tags.push(cap[1].to_ascii_uppercase());
        }
    }
    for bname in &sh.insert_block_names {
        let up = bname.trim().to_ascii_uppercase();
        if let Some(cap) = re_tag.captures(&up) {
            tags.push(cap[1].to_string());
        }
    }
    tags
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
