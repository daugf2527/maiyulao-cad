//! `cad-sidecar` — L3 sidecar & multi-sheet intelligence crate for `maiyulao-cad`.
//!
//! Provides four self-contained capabilities outside the geometry micro-kernel:
//! 1. [`project_graph`]: Multi-sheet `ProjectIR` relational join across `.dwg`/`.dxf`/`.dst`
//!    drawing sets with dangling detail-callout and cross-sheet contradiction detection.
//! 2. [`stroke_ocr`]: Dirty-CAD `TEXT == 0` exploded stroke-text spatial detector (`rstar`)
//!    producing geometric candidate ROIs for VLM crop-and-read handoff.
//! 3. [`accore_bridge`]: Safe sandboxed headless host bridge for Windows `.arx`/`.dbx`/`.dll`/`.vlx`
//!    plugins via `accoreconsole.exe` or `ZWCAD.exe /b`.
//! 4. [`lisp_probe`]: Zero-I/O, step-budgeted pure-Rust read-only AutoLISP DXF-group-code
//!    sandbox supporting `ssget`, `entget`, `assoc`, `tblsearch`, and `getvar`.

pub mod accore_bridge;
pub mod lisp_probe;
mod process_tree;
pub mod project_graph;
pub mod stroke_ocr;

pub use accore_bridge::{
    build_accore_invocation, execute_accore_invocation, validate_plugin_path, AccoreBridgeConfig,
    AccoreBridgeError, AccoreExecutionResult, AccoreInvocation, HostKind, PluginKind,
};
pub use lisp_probe::{
    eval_autolisp, eval_autolisp_with_config, LispConfig, LispError, LispEvalReport, LispSandbox,
    LispValue,
};
pub use process_tree::with_cancellation;
#[cfg(unix)]
pub use process_tree::InterruptiblePipe;
pub use project_graph::{
    normalize_sheet_no, register_project_lexicon_hooks, ContradictionKind,
    CrossSheetContradiction, DanglingCalloutRef, DetailCallout, DetailCalloutLink,
    DrawingNoSource, EquipmentMention, ProjectGraph, ProjectGraphError,
    ProjectLexiconHooks, ScheduleDefinition, SheetCircle, SheetFacts, SheetMeta, SheetRecord,
    SheetSummary, SheetText,
};
pub use stroke_ocr::{
    detect_exploded_stroke_text, ExplodedStrokeDiagnosis, StrokeOcrConfig, TextRoiBox,
};
