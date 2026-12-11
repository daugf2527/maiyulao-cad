//! Zero-code AutoCAD enterprise standards reuse powered by `acadrust` 0.6.9:
//! 1. [`dws_importer`]: Load `.dws` / `.dwt` (DWG or ASCII DXF) and `.toml` rule
//!    packs (supporting `inherits_dws`, `[semantic_layers]` virtual `0`-layer rules,
//!    and `[[compliance_rules]]`) and run `CHECKSTANDARDS` compliance audits.
//! 2. [`dst_sheet_set`]: Decrypt and inspect native AutoCAD `.dst` binary Sheet Set
//!    databases via `acadrust::sheet_set`.
//! 3. [`las_layer_state`]: Parse, serialize, import, and validate AutoCAD `.las`
//!    layer state files and in-document `ACAD_LAYERSTATES` via `acadrust::layer_state`.

use std::fmt;

pub mod dst_sheet_set;
pub mod dws_importer;
pub mod las_layer_state;

/// Unified error type for `cad-standards` operations.
#[derive(Debug)]
pub enum StandardsError {
    Io(std::io::Error),
    Cad(acadrust::DxfError),
    Toml(toml::de::Error),
    Regex(regex::Error),
    Parse(String),
}

impl fmt::Display for StandardsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Cad(e) => write!(f, "CAD decode error: {e}"),
            Self::Toml(e) => write!(f, "TOML parse error: {e}"),
            Self::Regex(e) => write!(f, "Regex error: {e}"),
            Self::Parse(msg) => write!(f, "Parse error: {msg}"),
        }
    }
}

impl std::error::Error for StandardsError {}

impl From<std::io::Error> for StandardsError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<acadrust::DxfError> for StandardsError {
    fn from(value: acadrust::DxfError) -> Self {
        Self::Cad(value)
    }
}

impl From<toml::de::Error> for StandardsError {
    fn from(value: toml::de::Error) -> Self {
        Self::Toml(value)
    }
}

impl From<regex::Error> for StandardsError {
    fn from(value: regex::Error) -> Self {
        Self::Regex(value)
    }
}

pub use dst_sheet_set::{
    read_dst_bytes, read_dst_database, read_dst_file, sheet_set_database_to_tree, SheetNode,
    SheetSetTree, SubsetNode,
};
pub use dws_importer::{
    check_document_against_standards, check_document_against_standards_with_metrics,
    classify_entity_semantic_layers, load_standards_from_document, load_standards_from_file,
    load_standards_from_toml_file, load_standards_from_toml_str, CadStandardsProfile,
    CanonicalDimStyle, CanonicalLayer, CanonicalTextStyle, ComplianceRule, ComplianceRuleResult,
    DimStyleViolation, LayerPropertyViolation, SemanticLayerMatchResult, SemanticLayerMatcher,
    StandardsAuditReport, TextStyleViolation, TitleBlockAttDef,
};
pub use las_layer_state::{
    extract_document_layer_states, import_las_into_document, parse_las_str, read_las_file,
    serialize_las, validate_document_against_layer_state, LayerStateDiffItem, LayerStateLayerInfo,
    LayerStateSummary, LayerStateValidationReport,
};
