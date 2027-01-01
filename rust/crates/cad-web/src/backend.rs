//! Dependency-inversion backend trait, pure DTOs, and HTTP error mapping.

use crate::http::codec::SharedBytes;
use cad_runtime::error_classify::{CadError, CadErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::path::Path;

/// Rendered SVG payload returned by [`WebCadBackend::render_svg`].
#[derive(Debug, Clone)]
pub struct WebDrawingSvg {
    pub layout: String,
    pub width: u32,
    pub height: u32,
    /// Unframed entity bounding box (`[xmin, ymin, xmax, ymax]`, before `picture_box` framing).
    pub bbox: [f64; 4],
    pub elements: usize,
    pub can_order: bool,
    pub unseen: bool,
    pub svg_bytes: SharedBytes,
}

/// Supported export formats (`web/shared/types.ts::EXPORT_KINDS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WebExportKind {
    Drawing,
    Dxf,
    Pdf,
    PdfAll,
    Svg,
    Png,
    CsvBlocks,
    CsvLayers,
    NotesDwg,
    NotesDxf,
}

impl WebExportKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "drawing" => Some(Self::Drawing),
            "dxf" => Some(Self::Dxf),
            "pdf" => Some(Self::Pdf),
            "pdf-all" => Some(Self::PdfAll),
            "svg" => Some(Self::Svg),
            "png" => Some(Self::Png),
            "csv-blocks" => Some(Self::CsvBlocks),
            "csv-layers" => Some(Self::CsvLayers),
            "notes-dwg" => Some(Self::NotesDwg),
            "notes-dxf" => Some(Self::NotesDxf),
            _ => None,
        }
    }

    pub const fn file_ext_and_suffix(self) -> (&'static str, &'static str) {
        match self {
            Self::Drawing => ("", "-edited"),
            Self::Dxf => (".dxf", ""),
            Self::Pdf => (".pdf", ""),
            Self::PdfAll => (".pdf", "-all-sheets"),
            Self::Svg => (".svg", ""),
            Self::Png => (".png", ""),
            Self::CsvBlocks => (".csv", "-blocks"),
            Self::CsvLayers => (".csv", "-layers"),
            Self::NotesDwg => (".dwg", "-reviewed"),
            Self::NotesDxf => (".dxf", "-reviewed"),
        }
    }
}

/// Annotation note pinned to world coordinates (`web/shared/types.ts::NoteText`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebNoteText {
    pub x: f64,
    pub y: f64,
    pub message: String,
}

/// Export request forwarded to [`WebCadBackend::export`].
#[derive(Debug, Clone, PartialEq)]
pub struct WebExportRequest {
    pub kind: WebExportKind,
    pub layout: String,
    pub notes: Vec<WebNoteText>,
    pub include_audit: bool,
}

/// Request parameters for [`WebCadBackend::pick_at_query`].
#[derive(Debug, Clone, Copy)]
pub struct WebPickQuery<'a> {
    pub layout: &'a str,
    pub bbox: [f64; 4],
    pub limit: usize,
    pub inside_only: bool,
}

/// Binary file returned by [`WebCadBackend::export`] and [`WebCadBackend::export_redline_pdf`].
#[derive(Debug, Clone)]
pub struct WebBinaryFile {
    pub data: Vec<u8>,
    pub file_name: String,
    pub content_type: String,
}

/// Inversion-of-control backend implemented by the L5 binary (`maiyulao-cad`).
///
/// Implementations should periodically check `cad_kernel::request_ctx::request_cancelled()`
/// so client disconnects immediately abort long-running operations.
pub trait WebCadBackend: Send + Sync + 'static {
    fn inspect(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError>;
    fn inspect_with_detail(
        &self,
        doc_path: &Path,
        layout: &str,
        full_info: bool,
    ) -> Result<Value, CadError> {
        let _ = full_info;
        self.inspect(doc_path, layout)
    }
    fn layers(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError>;
    fn layer_table(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError>;
    fn properties(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError>;
    fn properties_filtered(
        &self,
        doc_path: &Path,
        layout: &str,
        handles: Option<&[String]>,
    ) -> Result<Value, CadError> {
        let _ = handles;
        self.properties(doc_path, layout)
    }
    fn measure(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError>;
    fn measure_with_opts(
        &self,
        doc_path: &Path,
        layout: &str,
        fast: bool,
    ) -> Result<Value, CadError> {
        let _ = fast;
        self.measure(doc_path, layout)
    }
    fn rooms(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError>;
    fn rooms_binary(&self, doc_path: &Path, layout: &str) -> Result<Option<Vec<u8>>, CadError> {
        let _ = (doc_path, layout);
        Ok(None)
    }
    fn audit(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError>;
    fn audit_with_spec(&self, doc_path: &Path, layout: &str, spec: bool) -> Result<Value, CadError> {
        if spec {
            return Err(CadError::invalid_args("This backend does not support spec audit"));
        }
        self.audit(doc_path, layout)
    }
    fn instances(&self, doc_path: &Path, layout: &str, block: &str) -> Result<Value, CadError>;
    fn instances_binary(
        &self,
        doc_path: &Path,
        layout: &str,
        block: &str,
    ) -> Result<Option<Vec<u8>>, CadError> {
        let _ = (doc_path, layout, block);
        Ok(None)
    }
    fn search(&self, doc_path: &Path, layout: &str, text: &str) -> Result<Value, CadError>;
    fn pick_at(
        &self,
        doc_path: &Path,
        layout: &str,
        bbox: [f64; 4],
        limit: usize,
    ) -> Result<Value, CadError>;
    fn pick_at_query(&self, doc_path: &Path, query: WebPickQuery<'_>) -> Result<Value, CadError> {
        self.pick_at(doc_path, query.layout, query.bbox, query.limit)
    }
    fn pick_handles(
        &self,
        doc_path: &Path,
        layout: &str,
        handles: &[String],
    ) -> Result<Value, CadError>;
    fn pick_binary(&self, doc_path: &Path, layout: &str) -> Result<Option<SharedBytes>, CadError> {
        let _ = (doc_path, layout);
        Ok(None)
    }
    fn snap_json(&self, doc_path: &Path, layout: &str) -> Result<Value, CadError>;
    fn snap_binary(&self, doc_path: &Path, layout: &str) -> Result<SharedBytes, CadError>;
    fn render_svg(
        &self,
        doc_path: &Path,
        layout: &str,
        theme: &str,
    ) -> Result<WebDrawingSvg, CadError>;
    fn render_binary(
        &self,
        doc_path: &Path,
        layout: &str,
        theme: &str,
    ) -> Result<Option<WebDrawingSvg>, CadError> {
        let _ = (doc_path, layout, theme);
        Ok(None)
    }
    fn diff(&self, before: &Path, after: &Path, layout: &str) -> Result<Value, CadError>;
    fn export(&self, doc_path: &Path, req: &WebExportRequest) -> Result<WebBinaryFile, CadError>;
    fn export_redline_pdf(
        &self,
        before: &Path,
        after: &Path,
        layout: &str,
    ) -> Result<WebBinaryFile, CadError>;
    fn create_new(&self, units: &str, out_path: &Path) -> Result<Value, CadError>;
    fn apply_edit_json(
        &self,
        doc_path: &Path,
        snapshot_version: &str,
        operations: &[Value],
        out_path: &Path,
    ) -> Result<Value, CadError>;
    fn fingerprint(&self, doc_path: &Path) -> Result<String, CadError>;
    /// Notification fired after a document is removed from `DocStore` so backends can drop caches.
    fn on_doc_removed(&self, _doc_path: &Path) {}
    /// Notification fired after `DocStore::clean_up` clears all documents.
    fn on_clear_docs(&self) {}
}

/// Structured HTTP error matching `web/server/app.ts` and `cli/run.ts` wire payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

impl WebError {
    pub fn unprocessable(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status: 422,
            code: code.into(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn bad_request(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status: 400,
            code: code.into(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: 403,
            code: "FORBIDDEN".to_string(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: 404,
            code: "NOT_FOUND".to_string(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            status: 500,
            code: "SERVER_ERROR".to_string(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn service_unavailable(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status: 503,
            code: code.into(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn gateway_timeout(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status: 504,
            code: code.into(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn to_json_value(&self) -> Value {
        match &self.hint {
            Some(hint) => json!({
                "code": self.code,
                "message": self.message,
                "hint": hint,
            }),
            None => json!({
                "code": self.code,
                "message": self.message,
            }),
        }
    }
}

impl fmt::Display for WebError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for WebError {}

/// Map a [`CadError`] to an HTTP [`WebError`] using [`CadError::code`] and structured runtime tags.
pub fn map_cad_error(err: CadError) -> WebError {
    let code = err.code();
    let msg = err.message().trim_start();
    if code == CadErrorCode::RuntimeError {
        if msg.starts_with("Cancelled:") {
            return WebError::unprocessable(
                "CANCELLED",
                "This was stopped because it is no longer needed.",
            );
        }
        if msg.starts_with("CliMissing:") || msg.starts_with("CLI_MISSING:") {
            return WebError::service_unavailable(
                "CLI_MISSING",
                "The maiyulao-cad program is not installed.",
            );
        }
        if msg.starts_with("Timeout:") {
            return WebError::gateway_timeout(
                "TIMEOUT",
                "This took too long, so it was stopped.",
            );
        }
        return WebError {
            status: 500,
            code: "SERVER_ERROR".to_string(),
            message: err.message().to_string(),
            hint: Some(err.hint().to_string()),
        };
    }
    if code == CadErrorCode::ResourceLimit {
        return WebError {
            status: 503,
            code: code.as_str().to_string(),
            message: err.message().to_string(),
            hint: Some(err.hint().to_string()),
        };
    }
    WebError {
        status: 422,
        code: code.as_str().to_string(),
        message: err.message().to_string(),
        hint: Some(err.hint().to_string()),
    }
}

impl From<CadError> for WebError {
    fn from(err: CadError) -> Self {
        map_cad_error(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_cad_errors_to_expected_http_statuses() {
        let cancelled = map_cad_error(CadError::cancelled("client disconnected"));
        assert_eq!(cancelled.status, 422);
        assert_eq!(cancelled.code, "CANCELLED");

        let missing = map_cad_error(CadError::runtime("CliMissing: binary absent"));
        assert_eq!(missing.status, 503);
        assert_eq!(missing.code, "CLI_MISSING");

        let timeout = map_cad_error(CadError::runtime("Timeout: exceeded 180s"));
        assert_eq!(timeout.status, 504);
        assert_eq!(timeout.code, "TIMEOUT");

        let server = map_cad_error(CadError::runtime("unexpected failure"));
        assert_eq!(server.status, 500);
        assert_eq!(server.code, "SERVER_ERROR");

        let bad = map_cad_error(CadError::invalid_args("bad option"));
        assert_eq!(bad.status, 422);
        assert_eq!(bad.code, "INVALID_ARGS");

        let limit = map_cad_error(CadError::resource_limit("working set exhausted"));
        assert_eq!(limit.status, 503);
        assert_eq!(limit.code, "RESOURCE_LIMIT");
    }
}
