//! Single authoritative error classification and argument validation shared across
//! CLI (`bin/cadpeek_rs.rs`), MCP (`mcp_stdio.rs`), and PyO3 (`pyo3_bindings.rs`).

use std::fmt;

/// Structured error prefix classifier shared between `error_classify` and `scene_ir::source`.
pub fn reference_error(msg: &str) -> Option<(&'static str, &'static str)> {
    match msg.split_once(':')?.0 {
        "InputChanged" => Some(("INPUT_CHANGED", "Reload the drawing and restart at offset 0.")),
        "StaleSource" => Some((
            "STALE_SOURCE",
            "Query the handle again with the current layout and rotation.",
        )),
        "AmbiguousSource" => Some((
            "AMBIGUOUS_SOURCE",
            "Check the source document and insert path for duplicate identities.",
        )),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassifiedError {
    pub code: &'static str,
    pub exit_code: u8,
    pub hint: &'static str,
}

impl ClassifiedError {
    /// Resolve the typed [`CadErrorCode`] corresponding to this classification, if known.
    pub fn error_code(&self) -> Option<CadErrorCode> {
        CadErrorCode::from_code_str(self.code)
    }
}

/// Canonical machine-readable error codes shared by CLI, MCP, and PyO3.
///
/// Serves as the single source of truth for `(wire_code, default_exit_code, default_hint)`
/// across [`CadError`] and [`classify_error_message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CadErrorCode {
    UnknownTool,
    FileNotFound,
    OutputTooLarge,
    InvalidBBox,
    RulePackError,
    InvalidArgs,
    EmptyDrawing,
    UnsupportedFormat,
    LossyDwgWriteRefused,
    LossyWriteRefused,
    ExpectedChangesMismatch,
    ClosedWorldUnverified,
    ResourceLimit,
    ParseError,
    UpstreamPanic,
    InputChanged,
    StaleSource,
    AmbiguousSource,
    RuntimeError,
}

impl CadErrorCode {
    /// All canonical wire codes in declaration order.
    pub const ALL: [CadErrorCode; 19] = [
        Self::UnknownTool,
        Self::FileNotFound,
        Self::OutputTooLarge,
        Self::InvalidBBox,
        Self::RulePackError,
        Self::InvalidArgs,
        Self::EmptyDrawing,
        Self::UnsupportedFormat,
        Self::LossyDwgWriteRefused,
        Self::LossyWriteRefused,
        Self::ExpectedChangesMismatch,
        Self::ClosedWorldUnverified,
        Self::ResourceLimit,
        Self::ParseError,
        Self::UpstreamPanic,
        Self::InputChanged,
        Self::StaleSource,
        Self::AmbiguousSource,
        Self::RuntimeError,
    ];

    /// Canonical wire string emitted in CLI `--json` (`error_code`), MCP, and PyO3 envelopes.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnknownTool => "UNKNOWN_TOOL",
            Self::FileNotFound => "FILE_NOT_FOUND",
            Self::OutputTooLarge => "OUTPUT_TOO_LARGE",
            Self::InvalidBBox => "INVALID_BBOX",
            Self::RulePackError => "RULE_PACK_ERROR",
            Self::InvalidArgs => "INVALID_ARGS",
            Self::EmptyDrawing => "EMPTY_DRAWING",
            Self::UnsupportedFormat => "UNSUPPORTED_FORMAT",
            Self::LossyDwgWriteRefused => "LOSSY_DWG_WRITE_REFUSED",
            Self::LossyWriteRefused => "LOSSY_WRITE_REFUSED",
            Self::ExpectedChangesMismatch => "EXPECTED_CHANGES_MISMATCH",
            Self::ClosedWorldUnverified => "CLOSED_WORLD_UNVERIFIED",
            Self::ResourceLimit => "RESOURCE_LIMIT",
            Self::ParseError => "PARSE_ERROR",
            Self::UpstreamPanic => "UPSTREAM_PANIC",
            Self::InputChanged => "INPUT_CHANGED",
            Self::StaleSource => "STALE_SOURCE",
            Self::AmbiguousSource => "AMBIGUOUS_SOURCE",
            Self::RuntimeError => "RUNTIME_ERROR",
        }
    }

    /// Default CLI exit code (`2` for CLI/usage errors, `1` for runtime/parse/policy failures).
    pub const fn default_exit_code(self) -> u8 {
        match self {
            Self::UnknownTool | Self::InvalidBBox | Self::RulePackError | Self::InvalidArgs => 2,
            Self::FileNotFound
            | Self::OutputTooLarge
            | Self::EmptyDrawing
            | Self::UnsupportedFormat
            | Self::LossyDwgWriteRefused
            | Self::LossyWriteRefused
            | Self::ExpectedChangesMismatch
            | Self::ClosedWorldUnverified
            | Self::ResourceLimit
            | Self::ParseError
            | Self::UpstreamPanic
            | Self::InputChanged
            | Self::StaleSource
            | Self::AmbiguousSource
            | Self::RuntimeError => 1,
        }
    }

    /// Default actionable recovery hint for agents and CLI users.
    pub const fn default_hint(self) -> &'static str {
        match self {
            Self::UnknownTool => HINT_UNKNOWN_TOOL,
            Self::FileNotFound => HINT_FILE_NOT_FOUND,
            Self::OutputTooLarge => HINT_OUTPUT_TOO_LARGE,
            Self::InvalidBBox => HINT_INVALID_BBOX,
            Self::RulePackError => HINT_RULE_PACK_ERROR,
            Self::InvalidArgs => HINT_INVALID_ARGS,
            Self::EmptyDrawing => HINT_EMPTY_DRAWING,
            Self::UnsupportedFormat => HINT_UNSUPPORTED_FORMAT,
            Self::LossyDwgWriteRefused => HINT_LOSSY_DWG_WRITE_REFUSED,
            Self::LossyWriteRefused => HINT_LOSSY_WRITE_REFUSED,
            Self::ExpectedChangesMismatch => HINT_EXPECTED_CHANGES_MISMATCH,
            Self::ClosedWorldUnverified => HINT_CLOSED_WORLD_UNVERIFIED,
            Self::ResourceLimit => HINT_RESOURCE_BUDGET,
            Self::ParseError => HINT_PARSE_ERROR,
            Self::UpstreamPanic => HINT_UPSTREAM_PANIC,
            Self::InputChanged => HINT_INPUT_CHANGED,
            Self::StaleSource => HINT_STALE_SOURCE,
            Self::AmbiguousSource => HINT_AMBIGUOUS_SOURCE,
            Self::RuntimeError => HINT_RUNTIME,
        }
    }

    /// Canonical structured message prefix used when rendering a typed [`CadError`] to a string.
    pub const fn canonical_prefix(self) -> Option<&'static str> {
        match self {
            Self::UnknownTool => Some("UnknownTool"),
            Self::FileNotFound => Some("FileNotFound"),
            Self::OutputTooLarge => Some("OutputTooLarge"),
            Self::InvalidBBox => Some("InvalidBBox"),
            Self::RulePackError => Some("RulePackError"),
            Self::InvalidArgs => Some("InvalidArgs"),
            Self::EmptyDrawing => Some("EmptyFile"),
            Self::UnsupportedFormat => Some("UnsupportedFormat"),
            Self::LossyDwgWriteRefused => Some("LOSSY_DWG_WRITE_REFUSED"),
            Self::LossyWriteRefused => Some("LOSSY_WRITE_REFUSED"),
            Self::ExpectedChangesMismatch => Some("ExpectedChangesMismatch"),
            Self::ClosedWorldUnverified => Some("ClosedWorldUnverified"),
            Self::ResourceLimit => Some("ResourceLimitExceeded"),
            Self::ParseError => Some("DwgReadError"),
            Self::UpstreamPanic => Some("acadrust panicked"),
            Self::InputChanged => Some("InputChanged"),
            Self::StaleSource => Some("StaleSource"),
            Self::AmbiguousSource => Some("AmbiguousSource"),
            Self::RuntimeError => None,
        }
    }

    /// Convert into the legacy flat [`ClassifiedError`] record using default exit code & hint.
    pub const fn classify(self) -> ClassifiedError {
        ClassifiedError {
            code: self.as_str(),
            exit_code: self.default_exit_code(),
            hint: self.default_hint(),
        }
    }

    /// Parse a wire code string back into [`CadErrorCode`].
    pub fn from_code_str(code: &str) -> Option<Self> {
        match code {
            "UNKNOWN_TOOL" => Some(Self::UnknownTool),
            "FILE_NOT_FOUND" => Some(Self::FileNotFound),
            "OUTPUT_TOO_LARGE" => Some(Self::OutputTooLarge),
            "INVALID_BBOX" => Some(Self::InvalidBBox),
            "RULE_PACK_ERROR" => Some(Self::RulePackError),
            "INVALID_ARGS" => Some(Self::InvalidArgs),
            "EMPTY_DRAWING" => Some(Self::EmptyDrawing),
            "UNSUPPORTED_FORMAT" => Some(Self::UnsupportedFormat),
            "LOSSY_DWG_WRITE_REFUSED" => Some(Self::LossyDwgWriteRefused),
            "LOSSY_WRITE_REFUSED" => Some(Self::LossyWriteRefused),
            "EXPECTED_CHANGES_MISMATCH" => Some(Self::ExpectedChangesMismatch),
            "CLOSED_WORLD_UNVERIFIED" => Some(Self::ClosedWorldUnverified),
            "RESOURCE_LIMIT" => Some(Self::ResourceLimit),
            "PARSE_ERROR" => Some(Self::ParseError),
            "UPSTREAM_PANIC" => Some(Self::UpstreamPanic),
            "INPUT_CHANGED" => Some(Self::InputChanged),
            "STALE_SOURCE" => Some(Self::StaleSource),
            "AMBIGUOUS_SOURCE" => Some(Self::AmbiguousSource),
            "RUNTIME_ERROR" => Some(Self::RuntimeError),
            _ => None,
        }
    }
}

impl fmt::Display for CadErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BlockedObject {
    pub handle_hex: String,
    pub reason: String,
}

/// Strongly-typed error enum backing [`classify_error_message`].
///
/// New dispatch/validation code can construct typed variants directly, while legacy
/// `Result<_, String>` callers round-trip losslessly through [`CadError::from_message`]
/// and [`Display`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CadError {
    UnknownTool(String),
    FileNotFound(String),
    OutputTooLarge(String),
    InvalidBBox(String),
    RulePackError(String),
    InvalidArgs(String),
    EmptyDrawing(String),
    UnsupportedFormat {
        message: String,
        usage_error: bool,
    },
    LossyDwgWriteRefused(String),
    LossyWriteRefused(String),
    ExpectedChangesMismatch(String),
    ClosedWorldUnverified(String),
    ResourceLimit {
        message: String,
        memory_budget: bool,
    },
    ParseError(String),
    UpstreamPanic(String),
    InputChanged(String),
    StaleSource(String),
    AmbiguousSource(String),
    RuntimeError(String),
    BlockedBatch {
        code: CadErrorCode,
        message: String,
        blocked: Vec<BlockedObject>,
        total: usize,
    },
}

impl CadError {
    pub fn unknown_tool(msg: impl Into<String>) -> Self {
        Self::UnknownTool(msg.into())
    }

    pub fn file_not_found(msg: impl Into<String>) -> Self {
        Self::FileNotFound(msg.into())
    }

    /// `msg` with the code of the I/O error behind it. The error text itself is no evidence:
    /// Windows writes it in the system language.
    pub fn io(msg: impl Into<String>, err: &std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::NotFound => Self::file_not_found(msg),
            _ => Self::runtime(msg),
        }
    }

    pub fn output_too_large(msg: impl Into<String>) -> Self {
        Self::OutputTooLarge(msg.into())
    }

    pub fn invalid_bbox(msg: impl Into<String>) -> Self {
        Self::InvalidBBox(msg.into())
    }

    pub fn rule_pack_error(msg: impl Into<String>) -> Self {
        Self::RulePackError(msg.into())
    }

    pub fn invalid_args(msg: impl Into<String>) -> Self {
        Self::InvalidArgs(msg.into())
    }

    pub fn invalid_format(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        if msg.trim_start().starts_with("InvalidFormat:") {
            Self::InvalidArgs(msg)
        } else {
            Self::InvalidArgs(format!("InvalidFormat: {msg}"))
        }
    }

    pub fn invalid_point(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        if msg.trim_start().starts_with("InvalidPoint:") {
            Self::InvalidArgs(msg)
        } else {
            Self::InvalidArgs(format!("InvalidPoint: {msg}"))
        }
    }

    pub fn invalid_unit(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        if msg.trim_start().starts_with("InvalidUnit:") {
            Self::InvalidArgs(msg)
        } else {
            Self::InvalidArgs(format!("InvalidUnit: {msg}"))
        }
    }

    pub fn invalid_scale(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        if msg.trim_start().starts_with("InvalidScale:") {
            Self::InvalidArgs(msg)
        } else {
            Self::InvalidArgs(format!("InvalidScale: {msg}"))
        }
    }

    pub fn invalid_gap_tol(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        if msg.trim_start().starts_with("InvalidGapTol:") {
            Self::InvalidArgs(msg)
        } else {
            Self::InvalidArgs(format!("InvalidGapTol: {msg}"))
        }
    }

    pub fn empty_drawing(msg: impl Into<String>) -> Self {
        Self::EmptyDrawing(msg.into())
    }

    pub fn unsupported_format(msg: impl Into<String>) -> Self {
        Self::UnsupportedFormat {
            message: msg.into(),
            usage_error: false,
        }
    }

    pub fn unsupported_format_usage(msg: impl Into<String>) -> Self {
        Self::UnsupportedFormat {
            message: msg.into(),
            usage_error: true,
        }
    }

    pub fn lossy_dwg_write_refused(msg: impl Into<String>) -> Self {
        Self::LossyDwgWriteRefused(msg.into())
    }

    pub fn lossy_write_refused(msg: impl Into<String>) -> Self {
        Self::LossyWriteRefused(msg.into())
    }

    pub fn expected_changes_mismatch(msg: impl Into<String>) -> Self {
        Self::ExpectedChangesMismatch(msg.into())
    }

    pub fn closed_world_unverified(msg: impl Into<String>) -> Self {
        Self::ClosedWorldUnverified(msg.into())
    }

    pub fn resource_limit(msg: impl Into<String>) -> Self {
        Self::ResourceLimit {
            message: msg.into(),
            memory_budget: false,
        }
    }

    pub fn resource_memory_limit(msg: impl Into<String>) -> Self {
        Self::ResourceLimit {
            message: msg.into(),
            memory_budget: true,
        }
    }

    pub fn expansion_budget_exceeded(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        if msg.trim_start().starts_with("ExpansionBudgetExceeded:") {
            Self::ResourceLimit {
                message: msg,
                memory_budget: false,
            }
        } else {
            Self::ResourceLimit {
                message: format!("ExpansionBudgetExceeded: {msg}"),
                memory_budget: false,
            }
        }
    }

    pub fn parse_error(msg: impl Into<String>) -> Self {
        Self::ParseError(msg.into())
    }

    pub fn dwg_read_error(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        if msg.trim_start().starts_with("DwgReadError:") {
            Self::ParseError(msg)
        } else {
            Self::ParseError(format!("DwgReadError: {msg}"))
        }
    }

    pub fn dxf_read_error(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        if msg.trim_start().starts_with("DxfReadError:") {
            Self::ParseError(msg)
        } else {
            Self::ParseError(format!("DxfReadError: {msg}"))
        }
    }

    pub fn dwg_recovery_failed(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        if msg.trim_start().starts_with("DwgRecoveryFailed:") {
            Self::ParseError(msg)
        } else {
            Self::ParseError(format!("DwgRecoveryFailed: {msg}"))
        }
    }

    pub fn dxf_recovery_failed(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        if msg.trim_start().starts_with("DxfRecoveryFailed:") {
            Self::ParseError(msg)
        } else {
            Self::ParseError(format!("DxfRecoveryFailed: {msg}"))
        }
    }

    pub fn cancelled(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        if msg.trim_start().starts_with("Cancelled:") {
            Self::RuntimeError(msg)
        } else {
            Self::RuntimeError(format!("Cancelled: {msg}"))
        }
    }

    pub fn upstream_panic(msg: impl Into<String>) -> Self {
        Self::UpstreamPanic(msg.into())
    }

    pub fn input_changed(msg: impl Into<String>) -> Self {
        Self::InputChanged(msg.into())
    }

    pub fn stale_source(msg: impl Into<String>) -> Self {
        Self::StaleSource(msg.into())
    }

    pub fn ambiguous_source(msg: impl Into<String>) -> Self {
        Self::AmbiguousSource(msg.into())
    }

    pub fn runtime(msg: impl Into<String>) -> Self {
        Self::RuntimeError(msg.into())
    }

    pub fn with_blocked(self, blocked: Vec<BlockedObject>, total: usize) -> Self {
        if blocked.is_empty() {
            return self;
        }
        let code = self.code();
        let message = self.to_string();
        Self::BlockedBatch {
            code,
            message,
            blocked,
            total,
        }
    }

    pub fn blocked_report(&self) -> Option<(&[BlockedObject], usize)> {
        match self {
            Self::BlockedBatch { blocked, total, .. } => Some((blocked, *total)),
            _ => None,
        }
    }

    /// Canonical [`CadErrorCode`] for this error.
    pub const fn code(&self) -> CadErrorCode {
        match self {
            Self::UnknownTool(_) => CadErrorCode::UnknownTool,
            Self::FileNotFound(_) => CadErrorCode::FileNotFound,
            Self::OutputTooLarge(_) => CadErrorCode::OutputTooLarge,
            Self::InvalidBBox(_) => CadErrorCode::InvalidBBox,
            Self::RulePackError(_) => CadErrorCode::RulePackError,
            Self::InvalidArgs(_) => CadErrorCode::InvalidArgs,
            Self::EmptyDrawing(_) => CadErrorCode::EmptyDrawing,
            Self::UnsupportedFormat { .. } => CadErrorCode::UnsupportedFormat,
            Self::LossyDwgWriteRefused(_) => CadErrorCode::LossyDwgWriteRefused,
            Self::LossyWriteRefused(_) => CadErrorCode::LossyWriteRefused,
            Self::ExpectedChangesMismatch(_) => CadErrorCode::ExpectedChangesMismatch,
            Self::ClosedWorldUnverified(_) => CadErrorCode::ClosedWorldUnverified,
            Self::ResourceLimit { .. } => CadErrorCode::ResourceLimit,
            Self::ParseError(_) => CadErrorCode::ParseError,
            Self::UpstreamPanic(_) => CadErrorCode::UpstreamPanic,
            Self::InputChanged(_) => CadErrorCode::InputChanged,
            Self::StaleSource(_) => CadErrorCode::StaleSource,
            Self::AmbiguousSource(_) => CadErrorCode::AmbiguousSource,
            Self::RuntimeError(_) => CadErrorCode::RuntimeError,
            Self::BlockedBatch { code, .. } => *code,
        }
    }

    /// CLI exit code (`2` for usage errors including unsupported tile/EPSG CLI arguments, `1` otherwise).
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::UnsupportedFormat {
                usage_error: true, ..
            } => 2,
            _ => self.code().default_exit_code(),
        }
    }

    /// Actionable recovery hint for this error.
    pub const fn hint(&self) -> &'static str {
        match self {
            Self::ResourceLimit {
                memory_budget: true,
                ..
            } => HINT_RESOURCE_MEM,
            _ => self.code().default_hint(),
        }
    }

    /// Project into the canonical `(code, exit_code, hint)` wire classification.
    pub const fn classify(&self) -> ClassifiedError {
        ClassifiedError {
            code: self.code().as_str(),
            exit_code: self.exit_code(),
            hint: self.hint(),
        }
    }

    /// Underlying message text stored inside the variant.
    pub fn message(&self) -> &str {
        match self {
            Self::UnknownTool(m)
            | Self::FileNotFound(m)
            | Self::OutputTooLarge(m)
            | Self::InvalidBBox(m)
            | Self::RulePackError(m)
            | Self::InvalidArgs(m)
            | Self::EmptyDrawing(m)
            | Self::UnsupportedFormat { message: m, .. }
            | Self::LossyDwgWriteRefused(m)
            | Self::LossyWriteRefused(m)
            | Self::ExpectedChangesMismatch(m)
            | Self::ClosedWorldUnverified(m)
            | Self::ResourceLimit { message: m, .. }
            | Self::ParseError(m)
            | Self::UpstreamPanic(m)
            | Self::InputChanged(m)
            | Self::StaleSource(m)
            | Self::AmbiguousSource(m)
            | Self::RuntimeError(m)
            | Self::BlockedBatch { message: m, .. } => m,
        }
    }

    /// Parse any legacy or structured error string into a typed [`CadError`].
    ///
    /// Structured prefixes are matched strictly before any fallback heuristics so echoed user
    /// paths or layout names containing words like `"unsupported"` or `"parse"` never hijack
    /// the error code.
    pub fn from_message(msg: &str) -> Self {
        let trimmed = msg.trim_start();
        if let Some((code, _)) = reference_error(trimmed) {
            match code {
                "INPUT_CHANGED" => return Self::InputChanged(msg.to_string()),
                "STALE_SOURCE" => return Self::StaleSource(msg.to_string()),
                "AMBIGUOUS_SOURCE" => return Self::AmbiguousSource(msg.to_string()),
                _ => {}
            }
        }

        // 1. Strict structured prefixes (authoritative; immune to echoed paths/layout names).
        if trimmed.starts_with("UnknownTool:") {
            return Self::UnknownTool(msg.to_string());
        }
        if trimmed.starts_with("FileNotFound:") {
            return Self::FileNotFound(msg.to_string());
        }
        if trimmed.starts_with("OutputTooLarge:") {
            return Self::OutputTooLarge(msg.to_string());
        }
        if has_invalid_bbox_prefix(trimmed) {
            return Self::InvalidBBox(msg.to_string());
        }
        if trimmed.starts_with("RulePackError") {
            return Self::RulePackError(msg.to_string());
        }
        if has_invalid_args_prefix(trimmed) {
            return Self::InvalidArgs(msg.to_string());
        }
        if trimmed.starts_with("EmptyFile:") {
            return Self::EmptyDrawing(msg.to_string());
        }
        if has_unsupported_format_prefix(trimmed) {
            let usage_error = trimmed.starts_with("UnsupportedTileFormat:")
                || trimmed.starts_with("UnsupportedEPSG:");
            return Self::UnsupportedFormat {
                message: msg.to_string(),
                usage_error,
            };
        }
        if trimmed.starts_with("LOSSY_DWG_WRITE_REFUSED") {
            return Self::LossyDwgWriteRefused(msg.to_string());
        }
        if trimmed.starts_with("LOSSY_WRITE_REFUSED") {
            return Self::LossyWriteRefused(msg.to_string());
        }
        if trimmed.starts_with("ExpectedChangesMismatch:") {
            return Self::ExpectedChangesMismatch(msg.to_string());
        }
        if trimmed.starts_with("ClosedWorldUnverified:") {
            return Self::ClosedWorldUnverified(msg.to_string());
        }
        if trimmed.starts_with("ResourceLimitExceeded:") && trimmed.contains("available budget") {
            return Self::ResourceLimit {
                message: msg.to_string(),
                memory_budget: true,
            };
        }
        if trimmed.starts_with("ExpansionBudgetExceeded:")
            || trimmed.starts_with("ResourceLimitExceeded:")
        {
            return Self::ResourceLimit {
                message: msg.to_string(),
                memory_budget: false,
            };
        }
        if has_parse_error_prefix(trimmed) {
            return Self::ParseError(msg.to_string());
        }

        // 2. Controlled fallback for wrapped/OS/upstream error strings (prefix-scoped where possible).
        if trimmed.contains("LOSSY_DWG_WRITE_REFUSED") {
            return Self::LossyDwgWriteRefused(msg.to_string());
        }
        if trimmed.contains("LOSSY_WRITE_REFUSED") {
            return Self::LossyWriteRefused(msg.to_string());
        }
        if trimmed.contains("acadrust panicked") {
            return Self::UpstreamPanic(msg.to_string());
        }
        if trimmed.contains("ExpansionBudgetExceeded") || trimmed.contains("ResourceLimitExceeded")
        {
            return Self::ResourceLimit {
                message: msg.to_string(),
                memory_budget: trimmed.contains("available budget"),
            };
        }
        if trimmed.contains("FileNotFound") {
            return Self::FileNotFound(msg.to_string());
        }
        let low = trimmed.to_ascii_lowercase();
        if low.contains("no such file or directory") || low.contains("cannot find the file") {
            return Self::FileNotFound(msg.to_string());
        }
        if low.contains("empty drawing")
            || low.contains("no drawable bounding box")
            || low.contains("no layouts found")
            || low.contains("no non-empty layouts")
        {
            return Self::EmptyDrawing(msg.to_string());
        }
        if trimmed.contains("DwgReadError")
            || trimmed.contains("DxfReadError")
            || trimmed.contains("DwgRecoveryFailed")
            || trimmed.contains("DxfRecoveryFailed")
            || trimmed.contains("Invalid regex")
        {
            return Self::ParseError(msg.to_string());
        }

        Self::RuntimeError(msg.to_string())
    }
}

impl fmt::Display for CadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = self.message();
        let trimmed = msg.trim_start();
        let already_prefixed = match self {
            Self::UnknownTool(_) => trimmed.starts_with("UnknownTool:"),
            Self::FileNotFound(_) => trimmed.starts_with("FileNotFound:"),
            Self::OutputTooLarge(_) => trimmed.starts_with("OutputTooLarge:"),
            Self::InvalidBBox(_) => has_invalid_bbox_prefix(trimmed),
            Self::RulePackError(_) => trimmed.starts_with("RulePackError"),
            Self::InvalidArgs(_) => has_invalid_args_prefix(trimmed),
            Self::EmptyDrawing(_) => trimmed.starts_with("EmptyFile:"),
            Self::UnsupportedFormat { .. } => has_unsupported_format_prefix(trimmed),
            Self::LossyDwgWriteRefused(_) => trimmed.starts_with("LOSSY_DWG_WRITE_REFUSED"),
            Self::LossyWriteRefused(_) => trimmed.starts_with("LOSSY_WRITE_REFUSED"),
            Self::ExpectedChangesMismatch(_) => trimmed.starts_with("ExpectedChangesMismatch:"),
            Self::ClosedWorldUnverified(_) => trimmed.starts_with("ClosedWorldUnverified:"),
            Self::ResourceLimit { .. } => {
                trimmed.starts_with("ResourceLimitExceeded:")
                    || trimmed.starts_with("ExpansionBudgetExceeded:")
            }
            Self::ParseError(_) => has_parse_error_prefix(trimmed),
            Self::UpstreamPanic(_) => trimmed.contains("acadrust panicked"),
            Self::InputChanged(_) => trimmed.starts_with("InputChanged:"),
            Self::StaleSource(_) => trimmed.starts_with("StaleSource:"),
            Self::AmbiguousSource(_) => trimmed.starts_with("AmbiguousSource:"),
            Self::RuntimeError(_) | Self::BlockedBatch { .. } => true,
        };
        if already_prefixed {
            return f.write_str(msg);
        }
        match self {
            Self::UnsupportedFormat {
                usage_error: true, ..
            } => write!(f, "UnsupportedTileFormat: {msg}"),
            Self::ResourceLimit {
                memory_budget: true,
                ..
            } => {
                if trimmed.contains("available budget") {
                    write!(f, "ResourceLimitExceeded: {msg}")
                } else {
                    write!(f, "ResourceLimitExceeded: {msg} (exceeds available budget)")
                }
            }
            _ => match self.code().canonical_prefix() {
                Some(prefix) => write!(f, "{prefix}: {msg}"),
                None => f.write_str(msg),
            },
        }
    }
}

impl std::error::Error for CadError {}

impl From<CadError> for String {
    fn from(err: CadError) -> Self {
        err.to_string()
    }
}

impl From<String> for CadError {
    fn from(msg: String) -> Self {
        Self::from_message(&msg)
    }
}

impl From<&str> for CadError {
    fn from(msg: &str) -> Self {
        Self::from_message(msg)
    }
}

fn has_invalid_bbox_prefix(trimmed: &str) -> bool {
    trimmed.starts_with("InvalidBBox:")
        || trimmed.starts_with("--norm expects")
        || trimmed.starts_with("Expected 4 comma-separated numbers")
        || trimmed.starts_with("Invalid float:")
        || trimmed.starts_with("BBox coordinates must be finite")
}

fn is_layout_not_found(trimmed: &str) -> bool {
    trimmed
        .strip_prefix("Layout '")
        .is_some_and(|rest| rest.contains("' not found"))
}

fn has_invalid_args_prefix(trimmed: &str) -> bool {
    trimmed.starts_with("InvalidArgs:")
        || trimmed.starts_with("InvalidUnit:")
        || trimmed.starts_with("InvalidScale:")
        || trimmed.starts_with("InvalidGapTol:")
        || trimmed.starts_with("InvalidPoint:")
        || trimmed.starts_with("InvalidGCP:")
        || trimmed.starts_with("InvalidFormat:")
        || is_layout_not_found(trimmed)
}

fn has_unsupported_format_prefix(trimmed: &str) -> bool {
    trimmed.starts_with("Unsupported extension")
        || trimmed.starts_with("UnsupportedTileFormat:")
        || trimmed.starts_with("UnsupportedFormat:")
        || trimmed.starts_with("UnsupportedEPSG:")
        || trimmed.starts_with("Unsupported SHX")
}

fn has_parse_error_prefix(trimmed: &str) -> bool {
    trimmed.starts_with("DwgReadError:")
        || trimmed.starts_with("DxfReadError:")
        || trimmed.starts_with("DwgRecoveryFailed:")
        || trimmed.starts_with("DxfRecoveryFailed:")
        || trimmed.starts_with("Invalid regex")
}

const HINT_FILE_NOT_FOUND: &str =
    "Verify the input file or directory path exists and is readable.";
const HINT_INVALID_ARGS: &str =
    "Fix the argument named in the message; run `maiyulao-cad <command> --help` or `maiyulao-cad eval --dts` to list valid options, values and types.";
const HINT_INVALID_BBOX: &str =
    "Pass --bbox xmin,ymin,xmax,ymax or --norm u0,v0,u1,v1 in [0..1]";
const HINT_RULE_PACK_ERROR: &str =
    "Check the .maiyulao-context.toml / --context rule pack path, TOML/JSON syntax, and regex rules.";
const HINT_EMPTY_DRAWING: &str =
    "The file is empty or contains no drawable entities/layouts; check --layout or file size.";
const HINT_UNSUPPORTED_FORMAT: &str =
    "Supported CAD inputs are .dwg (AC1009-AC1032) and .dxf; raster/tile formats are png or jpg.";
const HINT_LOSSY_WRITE_REFUSED: &str =
    "Output would lose metadata, XDATA/handle fidelity, or custom/proxy records; keep the drawing read-only, write matching .dwg, or pass --allow-lossy (without --strict-lossless) to explicitly accept degraded output.";
const HINT_EXPECTED_CHANGES_MISMATCH: &str = "expected_changes differs from the edit's actual top-level handle sets of Model and the sheets. Set modified/added/removed to the got lists in the message (a dry_run without expected_changes lists them in impact), then retry.";
const HINT_CLOSED_WORLD_UNVERIFIED: &str = "The closed-world check could not confirm this edit. Split the batch, or omit expected_changes and assert with changed_handles; diff does not see invisible-layer entities or moves within its tolerance.";
const HINT_LOSSY_DWG_WRITE_REFUSED: &str =
    "If .dxf has no unsupported custom/proxy omissions, write .dxf with --strict-lossless; otherwise pass --allow-lossy (or --allow-lossy-dwg) to explicitly opt into degraded output.";
const HINT_RESOURCE_MEM: &str =
    "Reduce concurrency or drawing size. Check CADPEEK_WORKING_SET_MB and operating system limits.";
const HINT_RESOURCE_BUDGET: &str =
    "Input exceeds a safety resource budget (possible nested-block, DXF count, or OLE bomb); raise MAIYULAO_CAD_MAX_EXPANDED / MAIYULAO_CAD_MAX_OLE_BYTES only for trusted files.";
const HINT_UPSTREAM_PANIC: &str =
    "Upstream CAD parser panicked on malformed or unsupported structure; try converting the drawing to DXF (e.g. via ODA File Converter) and retry.";
const HINT_PARSE_ERROR: &str =
    "Check file integrity, DWG/DXF header, or regex syntax; run `maiyulao-cad doctor --json` if needed.";
const HINT_UNKNOWN_TOOL: &str =
    "Call `tools/list` to inspect available MCP tools for the active profile.";
const HINT_OUTPUT_TOO_LARGE: &str = "Narrow the request using degraded_hints[0].suggested_call, or raise CADPEEK_MCP_RESULT_MB (the limit never exceeds 32 MiB).";
const HINT_INPUT_CHANGED: &str = "Reload the drawing and restart at offset 0.";
const HINT_STALE_SOURCE: &str =
    "Query the handle again with the current layout and rotation.";
const HINT_AMBIGUOUS_SOURCE: &str =
    "Check the source document and insert path for duplicate identities.";
const HINT_RUNTIME: &str =
    "Inspect the error message or run `maiyulao-cad --help` / `maiyulao-cad doctor --json` for valid options.";

/// Classify any error string produced by core, CLI, MCP, or PyO3 into a canonical
/// `(error_code, exit_code, hint)` tuple via [`CadError`] / [`CadErrorCode`].
///
/// Structured prefixes are matched strictly before any fallback heuristics so echoed user
/// paths or layout names containing words like `"unsupported"` or `"parse"` never hijack
/// the error code.
pub fn classify_error_message(msg: &str) -> ClassifiedError {
    CadError::from_message(msg).classify()
}

/// Validate `--domain` value for `audit`, returning a typed [`CadError`].
pub fn validate_domain_typed(raw: &str) -> Result<&'static str, CadError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "core" => Ok("core"),
        "auto" => Ok("auto"),
        "aec" => Ok("aec"),
        "mcad" => Ok("mcad"),
        other => Err(CadError::invalid_args(format!(
            "invalid --domain '{other}' (expected core, auto, aec, or mcad)"
        ))),
    }
}

/// Validate `--domain` value for `audit`.
pub fn validate_domain(raw: &str) -> Result<&'static str, String> {
    validate_domain_typed(raw).map_err(String::from)
}

/// Validate `--theme` value across raster, PDF, SVG, tiles, frames, and diff redline outputs.
pub fn validate_theme_typed(raw: &str) -> Result<(), CadError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "color" | "light" | "white" | "dark" | "black" | "bw" | "mono" | "monochrome"
        | "grayscale" | "greyscale" => Ok(()),
        other => Err(CadError::invalid_args(format!(
            "invalid --theme '{other}' (expected color, light, dark, or bw)"
        ))),
    }
}

/// Validate `--theme` value across raster, PDF, SVG, tiles, frames, and diff redline outputs.
pub fn validate_theme(raw: &str) -> Result<(), String> {
    validate_theme_typed(raw).map_err(String::from)
}

/// Validate `--cad-format` / `cad_format` (`dwg` | `dxf`), returning a typed [`CadError`].
pub fn validate_cad_format_typed(raw: &str) -> Result<&'static str, CadError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dwg" => Ok("dwg"),
        "dxf" => Ok("dxf"),
        _ => Err(CadError::invalid_args(format!(
            "invalid 'cad_format' '{raw}' (expected 'dwg' or 'dxf')"
        ))),
    }
}

/// Validate `--cad-format` / `cad_format` (`dwg` | `dxf`).
pub fn validate_cad_format(raw: &str) -> Result<&'static str, String> {
    validate_cad_format_typed(raw).map_err(String::from)
}

/// Validate `--unit` / `unit` (`auto|mm|cm|m|in|ft`), returning a typed [`CadError`].
pub fn validate_unit_typed(raw: &str) -> Result<(), CadError> {
    let u = raw.trim().to_ascii_lowercase();
    if u.is_empty()
        || (u != "auto"
            && cad_plugin_api::rule_pack::unit_conversion_for(&u, "explicit").is_none())
    {
        return Err(CadError::invalid_unit(format!(
            "unsupported 'unit' '{raw}', expected auto|mm|cm|m|in|ft"
        )));
    }
    Ok(())
}

/// Validate `--unit` / `unit` (`auto|mm|cm|m|in|ft`).
pub fn validate_unit(raw: &str) -> Result<(), String> {
    validate_unit_typed(raw).map_err(String::from)
}

/// Validate `--scale` / `scale` (must be finite and > 0 when supplied), returning a typed [`CadError`].
pub fn validate_scale_typed(scale: Option<f64>) -> Result<Option<f64>, CadError> {
    if let Some(sc) = scale {
        if !sc.is_finite() || sc <= 0.0 {
            return Err(CadError::invalid_scale(format!(
                "'scale' must be finite and > 0 (got {sc})"
            )));
        }
    }
    Ok(scale)
}

/// Validate `--scale` / `scale` (must be finite and > 0 when supplied).
pub fn validate_scale(scale: Option<f64>) -> Result<Option<f64>, String> {
    validate_scale_typed(scale).map_err(String::from)
}

/// Validate `--gap-tol` (must be finite and >= 0 when supplied), returning a typed [`CadError`].
pub fn validate_gap_tol_typed(gap_tol: Option<f64>) -> Result<Option<f64>, CadError> {
    if let Some(gt) = gap_tol {
        if !gt.is_finite() || gt < 0.0 {
            return Err(CadError::invalid_gap_tol(format!(
                "--gap-tol must be finite and >= 0 (got {gt})"
            )));
        }
    }
    Ok(gap_tol)
}

/// Validate `--gap-tol` (must be finite and >= 0 when supplied).
pub fn validate_gap_tol(gap_tol: Option<f64>) -> Result<Option<f64>, String> {
    validate_gap_tol_typed(gap_tol).map_err(String::from)
}

/// Validate a finite non-negative floating-point option (`--tol`, `--min-area`, `--clash-tol`), returning a typed [`CadError`].
pub fn validate_finite_nonneg_typed(flag: &str, val: Option<f64>) -> Result<Option<f64>, CadError> {
    if let Some(v) = val {
        if !v.is_finite() || v < 0.0 {
            return Err(CadError::invalid_args(format!(
                "{flag} must be finite and >= 0 (got {v})"
            )));
        }
    }
    Ok(val)
}

/// Validate a finite non-negative floating-point option (`--tol`, `--min-area`, `--clash-tol`).
pub fn validate_finite_nonneg(flag: &str, val: Option<f64>) -> Result<Option<f64>, String> {
    validate_finite_nonneg_typed(flag, val).map_err(String::from)
}

/// Validate `--min-score` (must be finite and within [0.0, 1.0]), returning a typed [`CadError`].
pub fn validate_min_score_typed(val: f64) -> Result<f64, CadError> {
    if !val.is_finite() || !(0.0..=1.0).contains(&val) {
        return Err(CadError::invalid_args(format!(
            "--min-score must be finite and in [0.0..1.0] (got {val})"
        )));
    }
    Ok(val)
}

/// Validate `--min-score` (must be finite and within [0.0, 1.0]).
pub fn validate_min_score(val: f64) -> Result<f64, String> {
    validate_min_score_typed(val).map_err(String::from)
}

/// Validate normalized `[0.0..1.0]` non-degenerate `--norm` bounds `(u0, v0, u1, v1)`, returning a typed [`CadError`].
pub fn validate_norm4_typed(u0: f64, v0: f64, u1: f64, v1: f64) -> Result<(), CadError> {
    if !(u0.is_finite() && v0.is_finite() && u1.is_finite() && v1.is_finite())
        || !(0.0..=1.0).contains(&u0)
        || !(0.0..=1.0).contains(&v0)
        || !(0.0..=1.0).contains(&u1)
        || !(0.0..=1.0).contains(&v1)
    {
        return Err(CadError::invalid_bbox(format!(
            "InvalidBBox: --norm expects normalized [0.0..1.0] fractions, got ({u0}, {v0}, {u1}, {v1})"
        )));
    }
    if u0 == u1 || v0 == v1 {
        return Err(CadError::invalid_bbox(format!(
            "InvalidBBox: --norm expects non-degenerate [0.0..1.0] bounds with u0 != u1 and v0 != v1, got ({u0}, {v0}, {u1}, {v1})"
        )));
    }
    Ok(())
}

/// Validate normalized `[0.0..1.0]` non-degenerate `--norm` bounds `(u0, v0, u1, v1)`.
pub fn validate_norm4(u0: f64, v0: f64, u1: f64, v1: f64) -> Result<(), String> {
    validate_norm4_typed(u0, v0, u1, v1).map_err(String::from)
}

/// Validate a 4-tuple region bounding box `(x0, y0, x1, y1)` and normalize to `[xmin, ymin, xmax, ymax]`, returning a typed [`CadError`].
pub fn validate_region_bbox_typed(bb: (f64, f64, f64, f64)) -> Result<[f64; 4], CadError> {
    let (x0, y0, x1, y1) = bb;
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
        return Err(CadError::invalid_bbox(
            "region_bbox coordinates must be finite",
        ));
    }
    Ok([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
}

/// Validate a 4-tuple region bounding box `(x0, y0, x1, y1)` and normalize to `[xmin, ymin, xmax, ymax]`.
pub fn validate_region_bbox(bb: (f64, f64, f64, f64)) -> Result<[f64; 4], String> {
    validate_region_bbox_typed(bb).map_err(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_prefixes_win_over_echoed_paths() {
        assert_eq!(
            classify_error_message("InvalidUnit: unsupported --unit 'furlong'").code,
            "INVALID_ARGS"
        );
        assert_eq!(
            classify_error_message("InvalidArgs: unknown command 'parse_unsupported'").code,
            "INVALID_ARGS"
        );
        assert_eq!(
            classify_error_message("FileNotFound: /tmp/unsupported_parse_dir/a.dwg").code,
            "FILE_NOT_FOUND"
        );
        assert_eq!(
            classify_error_message("InputChanged: snapshot_version mismatch").code,
            "INPUT_CHANGED"
        );
        assert_eq!(
            classify_error_message("LOSSY_DWG_WRITE_REFUSED: needs --allow-lossy-dwg").code,
            "LOSSY_DWG_WRITE_REFUSED"
        );
        assert_eq!(
            classify_error_message("InvalidPoint: expected 'x,y'").exit_code,
            2
        );
        assert_eq!(
            classify_error_message("InvalidGCP: expected 4 numbers").exit_code,
            2
        );
        assert_eq!(
            classify_error_message("DwgRecoveryFailed: no usable drawing records").code,
            "PARSE_ERROR"
        );
        assert_eq!(
            classify_error_message("DxfRecoveryFailed: no usable drawing data after recovery").code,
            "PARSE_ERROR"
        );
    }

    #[test]
    fn output_too_large_prefix_is_classified() {
        let classified = classify_error_message(
            "OutputTooLarge: tool result of 2097152 bytes exceeds the 1048576-byte MCP result limit; narrow the request or raise CADPEEK_MCP_RESULT_MB",
        );
        assert_eq!(
            classified,
            ClassifiedError {
                code: "OUTPUT_TOO_LARGE",
                exit_code: 1,
                hint: HINT_OUTPUT_TOO_LARGE,
            }
        );
        // Only the leading prefix counts; the same words inside an echoed path do not.
        assert_eq!(
            classify_error_message("Failed reading 'OutputTooLarge: report.dwg'").code,
            "RUNTIME_ERROR"
        );
    }

    #[test]
    fn closed_world_prefixes_have_own_codes() {
        assert_eq!(
            classify_error_message("ExpectedChangesMismatch: modified expected [] got [32]"),
            ClassifiedError {
                code: "EXPECTED_CHANGES_MISMATCH",
                exit_code: 1,
                hint: HINT_EXPECTED_CHANGES_MISMATCH,
            }
        );
        assert_eq!(
            classify_error_message("ClosedWorldUnverified: diff truncated"),
            ClassifiedError {
                code: "CLOSED_WORLD_UNVERIFIED",
                exit_code: 1,
                hint: HINT_CLOSED_WORLD_UNVERIFIED,
            }
        );
        // The strict prefix wins over the ResourceLimitExceeded / LOSSY fallbacks it wraps.
        assert_eq!(
            classify_error_message(
                "ClosedWorldUnverified: diff failed: ResourceLimitExceeded: x exceeds available budget"
            )
            .code,
            "CLOSED_WORLD_UNVERIFIED"
        );
        assert_eq!(
            classify_error_message("LOSSY_WRITE_REFUSED: unintended edit at 3"),
            ClassifiedError {
                code: "LOSSY_WRITE_REFUSED",
                exit_code: 1,
                hint: HINT_LOSSY_WRITE_REFUSED,
            }
        );
    }

    #[test]
    fn cad_error_code_and_enum_roundtrip_all_variants() {
        for code in CadErrorCode::ALL {
            assert_eq!(CadErrorCode::from_code_str(code.as_str()), Some(code));
            assert_eq!(code.to_string(), code.as_str());
            let classified = code.classify();
            assert_eq!(classified.code, code.as_str());
            assert_eq!(classified.error_code(), Some(code));
            assert!(matches!(classified.exit_code, 1 | 2));
            assert!(!classified.hint.is_empty());
        }

        let cases: Vec<(CadError, CadErrorCode, u8, &'static str)> = vec![
            (CadError::unknown_tool("cad_foo"), CadErrorCode::UnknownTool, 2, HINT_UNKNOWN_TOOL),
            (CadError::file_not_found("/missing.dwg"), CadErrorCode::FileNotFound, 1, HINT_FILE_NOT_FOUND),
            (CadError::output_too_large("too big"), CadErrorCode::OutputTooLarge, 1, HINT_OUTPUT_TOO_LARGE),
            (CadError::invalid_bbox("bad box"), CadErrorCode::InvalidBBox, 2, HINT_INVALID_BBOX),
            (CadError::rule_pack_error("bad toml"), CadErrorCode::RulePackError, 2, HINT_RULE_PACK_ERROR),
            (CadError::invalid_args("bad flag"), CadErrorCode::InvalidArgs, 2, HINT_INVALID_ARGS),
            (CadError::empty_drawing("no entities"), CadErrorCode::EmptyDrawing, 1, HINT_EMPTY_DRAWING),
            (CadError::unsupported_format(".txt"), CadErrorCode::UnsupportedFormat, 1, HINT_UNSUPPORTED_FORMAT),
            (CadError::unsupported_format_usage("bmp"), CadErrorCode::UnsupportedFormat, 2, HINT_UNSUPPORTED_FORMAT),
            (CadError::lossy_dwg_write_refused("R12"), CadErrorCode::LossyDwgWriteRefused, 1, HINT_LOSSY_DWG_WRITE_REFUSED),
            (CadError::lossy_write_refused("xdata"), CadErrorCode::LossyWriteRefused, 1, HINT_LOSSY_WRITE_REFUSED),
            (CadError::expected_changes_mismatch("diff"), CadErrorCode::ExpectedChangesMismatch, 1, HINT_EXPECTED_CHANGES_MISMATCH),
            (CadError::closed_world_unverified("truncated"), CadErrorCode::ClosedWorldUnverified, 1, HINT_CLOSED_WORLD_UNVERIFIED),
            (CadError::resource_limit("nested blocks"), CadErrorCode::ResourceLimit, 1, HINT_RESOURCE_BUDGET),
            (CadError::resource_memory_limit("working set"), CadErrorCode::ResourceLimit, 1, HINT_RESOURCE_MEM),
            (CadError::parse_error("bad header"), CadErrorCode::ParseError, 1, HINT_PARSE_ERROR),
            (CadError::upstream_panic("index oob"), CadErrorCode::UpstreamPanic, 1, HINT_UPSTREAM_PANIC),
            (CadError::input_changed("mtime"), CadErrorCode::InputChanged, 1, HINT_INPUT_CHANGED),
            (CadError::stale_source("handle gone"), CadErrorCode::StaleSource, 1, HINT_STALE_SOURCE),
            (CadError::ambiguous_source("two rows"), CadErrorCode::AmbiguousSource, 1, HINT_AMBIGUOUS_SOURCE),
            (CadError::runtime("unexpected io"), CadErrorCode::RuntimeError, 1, HINT_RUNTIME),
        ];

        for (err, expected_code, expected_exit, expected_hint) in cases {
            assert_eq!(err.code(), expected_code);
            assert_eq!(err.exit_code(), expected_exit);
            assert_eq!(err.hint(), expected_hint);
            let rendered = err.to_string();
            let reparsed = CadError::from_message(&rendered);
            assert_eq!(reparsed.code(), expected_code, "roundtrip failed for {rendered}");
            assert_eq!(
                classify_error_message(&rendered),
                ClassifiedError {
                    code: expected_code.as_str(),
                    exit_code: expected_exit,
                    hint: expected_hint,
                },
                "classify mismatch for {rendered}"
            );
            // Display does not double-prefix already-prefixed messages.
            assert_eq!(reparsed.to_string(), rendered);
        }
    }

    #[test]
    fn unsupported_format_distinguishes_usage_vs_runtime_exit_codes() {
        let tile = classify_error_message("UnsupportedTileFormat: webp");
        assert_eq!(tile.code, "UNSUPPORTED_FORMAT");
        assert_eq!(tile.exit_code, 2);

        let epsg = classify_error_message("UnsupportedEPSG: 999999");
        assert_eq!(epsg.code, "UNSUPPORTED_FORMAT");
        assert_eq!(epsg.exit_code, 2);

        let ext = classify_error_message("Unsupported extension: .step");
        assert_eq!(ext.code, "UNSUPPORTED_FORMAT");
        assert_eq!(ext.exit_code, 1);
    }

    #[test]
    fn resource_limit_distinguishes_memory_vs_budget_hints() {
        let mem = classify_error_message(
            "ResourceLimitExceeded: working set exceeds available budget",
        );
        assert_eq!(mem.code, "RESOURCE_LIMIT");
        assert_eq!(mem.hint, HINT_RESOURCE_MEM);

        let exp = classify_error_message("ExpansionBudgetExceeded: 16M entities");
        assert_eq!(exp.code, "RESOURCE_LIMIT");
        assert_eq!(exp.hint, HINT_RESOURCE_BUDGET);
    }

    #[test]
    fn validators_reject_invalid_values() {
        assert!(validate_domain("bogus").is_err());
        assert_eq!(validate_domain("AEC").unwrap(), "aec");
        assert!(validate_theme("bogus").is_err());
        assert!(validate_theme("light").is_ok());
        assert_eq!(validate_cad_format("DXF").unwrap(), "dxf");
        assert!(validate_cad_format("obj").is_err());
        assert!(validate_unit("mm").is_ok());
        assert!(validate_unit("auto").is_ok());
        assert!(validate_unit("furlong").is_err());
        assert!(validate_scale(Some(20.0)).is_ok());
        assert!(validate_scale(Some(0.0)).is_err());
        assert!(validate_scale(Some(-5.0)).is_err());
        assert!(validate_scale(Some(f64::NAN)).is_err());
        assert!(validate_gap_tol(Some(-1.0)).is_err());
        assert!(validate_gap_tol(Some(f64::NAN)).is_err());
        assert!(validate_finite_nonneg("--tol", Some(f64::NAN)).is_err());
        assert!(validate_finite_nonneg("--min-area", Some(-0.1)).is_err());
        assert!(validate_min_score(1.5).is_err());
        assert!(validate_min_score(f64::NAN).is_err());
        assert!(validate_norm4(0.0, 0.0, 1.0, 1.0).is_ok());
        assert!(validate_norm4(-0.1, 0.0, 1.0, 1.0).is_err());
        assert!(validate_norm4(0.5, 0.0, 0.5, 1.0).is_err());
        assert!(validate_region_bbox((f64::NAN, 0.0, 10.0, 10.0)).is_err());
    }

    #[test]
    fn io_errors_are_classified_by_kind_and_not_by_text() {
        use std::io::{Error, ErrorKind};
        let localized = Error::new(ErrorKind::NotFound, "系统找不到指定的文件。 (os error 2)");
        let missing = CadError::io(format!("Failed reading x: {localized}"), &localized);
        assert_eq!(missing.code(), CadErrorCode::FileNotFound);
        assert_eq!(missing.message(), "Failed reading x: 系统找不到指定的文件。 (os error 2)");

        let denied = Error::new(ErrorKind::PermissionDenied, "no such file or directory");
        assert_eq!(CadError::io(denied.to_string(), &denied).code(), CadErrorCode::RuntimeError);
    }

    #[test]
    fn typed_validators_and_string_conversion() {
        let fmt_err = CadError::invalid_format("bad format");
        assert_eq!(fmt_err.code(), CadErrorCode::InvalidArgs);
        assert_eq!(fmt_err.to_string(), "InvalidFormat: bad format");

        let pt_err = CadError::invalid_point("expected x,y");
        assert_eq!(pt_err.code(), CadErrorCode::InvalidArgs);
        assert_eq!(pt_err.to_string(), "InvalidPoint: expected x,y");

        let from_str: CadError = "FileNotFound: /missing.dwg".to_string().into();
        assert_eq!(from_str.code(), CadErrorCode::FileNotFound);
        assert_eq!(from_str.exit_code(), 1);

        assert_eq!(
            validate_theme_typed("neon").unwrap_err().code(),
            CadErrorCode::InvalidArgs
        );
        assert_eq!(
            validate_unit_typed("furlong").unwrap_err().code(),
            CadErrorCode::InvalidArgs
        );
        assert!(validate_unit_typed("furlong")
            .unwrap_err()
            .to_string()
            .starts_with("InvalidUnit:"));
        assert_eq!(
            validate_norm4_typed(0.5, 0.0, 0.5, 1.0).unwrap_err().code(),
            CadErrorCode::InvalidBBox
        );
        assert_eq!(
            validate_region_bbox_typed((f64::NAN, 0.0, 1.0, 1.0))
                .unwrap_err()
                .code(),
            CadErrorCode::InvalidBBox
        );

        let layout_msg = "Layout 'NoSuchLayout' not found. Available: [\"Model\"]";
        let layout_err = CadError::from_message(layout_msg);
        assert_eq!(layout_err.code(), CadErrorCode::InvalidArgs);
        assert_eq!(layout_err.exit_code(), 2);
        assert_eq!(layout_err.to_string(), layout_msg);

        let exp = CadError::expansion_budget_exceeded("too many entities");
        assert_eq!(exp.code(), CadErrorCode::ResourceLimit);
        assert_eq!(exp.to_string(), "ExpansionBudgetExceeded: too many entities");
        assert_eq!(CadError::dxf_read_error("bad header").to_string(), "DxfReadError: bad header");
        assert_eq!(CadError::dwg_read_error("bad header").to_string(), "DwgReadError: bad header");
        assert_eq!(
            CadError::dwg_recovery_failed("broken").to_string(),
            "DwgRecoveryFailed: broken"
        );
        assert_eq!(
            CadError::dxf_recovery_failed("broken").to_string(),
            "DxfRecoveryFailed: broken"
        );
        assert_eq!(CadError::cancelled("request cancelled").code(), CadErrorCode::RuntimeError);
        assert_eq!(
            CadError::cancelled("request cancelled").to_string(),
            "Cancelled: request cancelled"
        );
    }
}
