//! Single authoritative error classification and argument validation shared across
//! CLI (`bin/cadpeek_rs.rs`), MCP (`mcp_stdio.rs`), and PyO3 (`pyo3_bindings.rs`).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassifiedError {
    pub code: &'static str,
    pub exit_code: u8,
    pub hint: &'static str,
}

const HINT_FILE_NOT_FOUND: &str =
    "Verify the input file or directory path exists and is readable.";
const HINT_INVALID_ARGS: &str =
    "Check mutually exclusive or unsupported query/command filter flags; run `maiyulao-cad schema` for valid combinations.";
const HINT_INVALID_BBOX: &str =
    "Pass --bbox xmin,ymin,xmax,ymax or --norm u0,v0,u1,v1 in [0..1]";
const HINT_EMPTY_DRAWING: &str =
    "The file is empty or contains no drawable entities/layouts; check --layout or file size.";
const HINT_UNSUPPORTED_FORMAT: &str =
    "Supported CAD inputs are .dwg (AC1009-AC1032) and .dxf; raster/tile formats are png or jpg.";
const HINT_LOSSY_WRITE_REFUSED: &str =
    "Output would lose metadata, XDATA/handle fidelity, or custom records; write to .dwg (matching source version) or omit --strict-lossless to accept explicitly degraded output.";
const HINT_EXPECTED_CHANGES_MISMATCH: &str = "expected_changes differs from the edit's actual top-level Model handle sets. Set modified/added/removed to the got lists in the message (a dry_run without expected_changes lists them in impact), then retry.";
const HINT_CLOSED_WORLD_UNVERIFIED: &str = "The closed-world check could not confirm this edit. Split the batch, or omit expected_changes and assert with changed_handles; diff does not see invisible-layer entities, lineweight/linetype, or moves within its tolerance.";
const HINT_LOSSY_DWG_WRITE_REFUSED: &str =
    "Try .dxf with --strict-lossless to check fidelity, or pass --allow-lossy-dwg to explicitly opt into degraded DWG output.";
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
const HINT_RUNTIME: &str =
    "Inspect the error message or run `maiyulao-cad schema` / `maiyulao-cad doctor --json` for valid options.";

/// Classify any error string produced by core, CLI, MCP, or PyO3 into a canonical
/// `(error_code, exit_code, hint)` tuple.
///
/// Structured prefixes are matched strictly before any fallback heuristics so echoed user
/// paths or layout names containing words like `"unsupported"` or `"parse"` never hijack
/// the error code.
pub fn classify_error_message(msg: &str) -> ClassifiedError {
    let trimmed = msg.trim_start();
    if let Some((code, hint)) = crate::scene_ir::source::reference_error(trimmed) {
        let exit_code = if code.starts_with("INVALID_") { 2 } else { 1 };
        return ClassifiedError { code, exit_code, hint };
    }

    // 1. Strict structured prefixes (authoritative; immune to echoed paths/layout names).
    if trimmed.starts_with("UnknownTool:") {
        return ClassifiedError {
            code: "UNKNOWN_TOOL",
            exit_code: 2,
            hint: HINT_UNKNOWN_TOOL,
        };
    }
    if trimmed.starts_with("FileNotFound:") {
        return ClassifiedError {
            code: "FILE_NOT_FOUND",
            exit_code: 1,
            hint: HINT_FILE_NOT_FOUND,
        };
    }
    if trimmed.starts_with("OutputTooLarge:") {
        return ClassifiedError {
            code: "OUTPUT_TOO_LARGE",
            exit_code: 1,
            hint: HINT_OUTPUT_TOO_LARGE,
        };
    }
    if trimmed.starts_with("InvalidBBox:")
        || trimmed.starts_with("--norm expects")
        || trimmed.starts_with("Expected 4 comma-separated numbers")
        || trimmed.starts_with("Invalid float:")
        || trimmed.starts_with("BBox coordinates must be finite")
    {
        return ClassifiedError {
            code: "INVALID_BBOX",
            exit_code: 2,
            hint: HINT_INVALID_BBOX,
        };
    }
    if trimmed.starts_with("RulePackError") {
        return ClassifiedError {
            code: "RULE_PACK_ERROR",
            exit_code: 2,
            hint: "Check the .maiyulao-context.toml / --context rule pack path, TOML/JSON syntax, and regex rules.",
        };
    }
    if trimmed.starts_with("InvalidArgs:")
        || trimmed.starts_with("InvalidUnit:")
        || trimmed.starts_with("InvalidScale:")
        || trimmed.starts_with("InvalidGapTol:")
        || trimmed.starts_with("InvalidPoint:")
        || trimmed.starts_with("InvalidGCP:")
        || trimmed.starts_with("Invalid --note")
        || trimmed.starts_with("Invalid notes JSON")
        || trimmed.starts_with("Invalid JSON context")
        || trimmed.starts_with("InvalidFormat:")
    {
        return ClassifiedError {
            code: "INVALID_ARGS",
            exit_code: 2,
            hint: HINT_INVALID_ARGS,
        };
    }
    if trimmed.starts_with("EmptyFile:") {
        return ClassifiedError {
            code: "EMPTY_DRAWING",
            exit_code: 1,
            hint: HINT_EMPTY_DRAWING,
        };
    }
    if trimmed.starts_with("Unsupported extension")
        || trimmed.starts_with("UnsupportedTileFormat:")
        || trimmed.starts_with("UnsupportedFormat:")
        || trimmed.starts_with("UnsupportedEPSG:")
        || trimmed.starts_with("Unsupported SHX")
    {
        let exit_code = if trimmed.starts_with("UnsupportedTileFormat:")
            || trimmed.starts_with("UnsupportedEPSG:")
        {
            2
        } else {
            1
        };
        return ClassifiedError {
            code: "UNSUPPORTED_FORMAT",
            exit_code,
            hint: HINT_UNSUPPORTED_FORMAT,
        };
    }
    if trimmed.starts_with("LOSSY_DWG_WRITE_REFUSED") {
        return ClassifiedError {
            code: "LOSSY_DWG_WRITE_REFUSED",
            exit_code: 1,
            hint: HINT_LOSSY_DWG_WRITE_REFUSED,
        };
    }
    if trimmed.starts_with("LOSSY_WRITE_REFUSED") {
        return ClassifiedError {
            code: "LOSSY_WRITE_REFUSED",
            exit_code: 1,
            hint: HINT_LOSSY_WRITE_REFUSED,
        };
    }
    if trimmed.starts_with("ExpectedChangesMismatch:") {
        return ClassifiedError {
            code: "EXPECTED_CHANGES_MISMATCH",
            exit_code: 1,
            hint: HINT_EXPECTED_CHANGES_MISMATCH,
        };
    }
    if trimmed.starts_with("ClosedWorldUnverified:") {
        return ClassifiedError {
            code: "CLOSED_WORLD_UNVERIFIED",
            exit_code: 1,
            hint: HINT_CLOSED_WORLD_UNVERIFIED,
        };
    }
    if trimmed.starts_with("ResourceLimitExceeded:") && trimmed.contains("available budget") {
        return ClassifiedError {
            code: "RESOURCE_LIMIT",
            exit_code: 1,
            hint: HINT_RESOURCE_MEM,
        };
    }
    if trimmed.starts_with("ExpansionBudgetExceeded:")
        || trimmed.starts_with("ResourceLimitExceeded:")
    {
        return ClassifiedError {
            code: "RESOURCE_LIMIT",
            exit_code: 1,
            hint: HINT_RESOURCE_BUDGET,
        };
    }
    if trimmed.starts_with("DwgReadError:")
        || trimmed.starts_with("DxfReadError:")
        || trimmed.starts_with("DwgRecoveryFailed:")
        || trimmed.starts_with("DxfRecoveryFailed:")
        || trimmed.starts_with("Invalid regex")
    {
        return ClassifiedError {
            code: "PARSE_ERROR",
            exit_code: 1,
            hint: HINT_PARSE_ERROR,
        };
    }

    // 2. Controlled fallback for wrapped/OS/upstream error strings (prefix-scoped where possible).
    if trimmed.contains("LOSSY_DWG_WRITE_REFUSED") {
        return ClassifiedError {
            code: "LOSSY_DWG_WRITE_REFUSED",
            exit_code: 1,
            hint: HINT_LOSSY_DWG_WRITE_REFUSED,
        };
    }
    if trimmed.contains("LOSSY_WRITE_REFUSED") {
        return ClassifiedError {
            code: "LOSSY_WRITE_REFUSED",
            exit_code: 1,
            hint: HINT_LOSSY_WRITE_REFUSED,
        };
    }
    if trimmed.contains("acadrust panicked") {
        return ClassifiedError {
            code: "UPSTREAM_PANIC",
            exit_code: 1,
            hint: HINT_UPSTREAM_PANIC,
        };
    }
    if trimmed.contains("ExpansionBudgetExceeded") || trimmed.contains("ResourceLimitExceeded") {
        return ClassifiedError {
            code: "RESOURCE_LIMIT",
            exit_code: 1,
            hint: if trimmed.contains("available budget") {
                HINT_RESOURCE_MEM
            } else {
                HINT_RESOURCE_BUDGET
            },
        };
    }
    if trimmed.contains("FileNotFound") {
        return ClassifiedError {
            code: "FILE_NOT_FOUND",
            exit_code: 1,
            hint: HINT_FILE_NOT_FOUND,
        };
    }
    let low = trimmed.to_ascii_lowercase();
    if low.contains("no such file or directory") || low.contains("cannot find the file") {
        return ClassifiedError {
            code: "FILE_NOT_FOUND",
            exit_code: 1,
            hint: HINT_FILE_NOT_FOUND,
        };
    }
    if low.contains("empty drawing")
        || low.contains("no drawable bounding box")
        || low.contains("no layouts found")
        || low.contains("no non-empty layouts")
    {
        return ClassifiedError {
            code: "EMPTY_DRAWING",
            exit_code: 1,
            hint: HINT_EMPTY_DRAWING,
        };
    }
    if trimmed.contains("DwgReadError")
        || trimmed.contains("DxfReadError")
        || trimmed.contains("DwgRecoveryFailed")
        || trimmed.contains("DxfRecoveryFailed")
        || trimmed.contains("Invalid regex")
    {
        return ClassifiedError {
            code: "PARSE_ERROR",
            exit_code: 1,
            hint: HINT_PARSE_ERROR,
        };
    }

    ClassifiedError {
        code: "RUNTIME_ERROR",
        exit_code: 1,
        hint: HINT_RUNTIME,
    }
}

/// Validate `--domain` value for `audit`.
pub fn validate_domain(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "core" => Ok("core"),
        "auto" => Ok("auto"),
        "aec" => Ok("aec"),
        "mcad" => Ok("mcad"),
        other => Err(format!(
            "InvalidArgs: invalid --domain '{other}' (expected core, auto, aec, or mcad)"
        )),
    }
}

/// Validate `--theme` value across raster, PDF, SVG, tiles, frames, and diff redline outputs.
pub fn validate_theme(raw: &str) -> Result<(), String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "color" | "light" | "white" | "dark" | "black" | "bw" | "mono" | "monochrome"
        | "grayscale" | "greyscale" => Ok(()),
        other => Err(format!(
            "InvalidArgs: invalid --theme '{other}' (expected color, light, dark, or bw)"
        )),
    }
}

/// Validate `--gap-tol` (must be finite and >= 0 when supplied).
pub fn validate_gap_tol(gap_tol: Option<f64>) -> Result<Option<f64>, String> {
    if let Some(gt) = gap_tol {
        if !gt.is_finite() || gt < 0.0 {
            return Err(format!(
                "InvalidGapTol: --gap-tol must be finite and >= 0 (got {gt})"
            ));
        }
    }
    Ok(gap_tol)
}

/// Validate a finite non-negative floating-point option (`--tol`, `--min-area`, `--clash-tol`).
pub fn validate_finite_nonneg(flag: &str, val: Option<f64>) -> Result<Option<f64>, String> {
    if let Some(v) = val {
        if !v.is_finite() || v < 0.0 {
            return Err(format!(
                "InvalidArgs: {flag} must be finite and >= 0 (got {v})"
            ));
        }
    }
    Ok(val)
}

/// Validate `--min-score` (must be finite and within [0.0, 1.0]).
pub fn validate_min_score(val: f64) -> Result<f64, String> {
    if !val.is_finite() || !(0.0..=1.0).contains(&val) {
        return Err(format!(
            "InvalidArgs: --min-score must be finite and in [0.0..1.0] (got {val})"
        ));
    }
    Ok(val)
}

/// Validate a 4-tuple region bounding box `(x0, y0, x1, y1)` and normalize to `[xmin, ymin, xmax, ymax]`.
pub fn validate_region_bbox(bb: (f64, f64, f64, f64)) -> Result<[f64; 4], String> {
    let (x0, y0, x1, y1) = bb;
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
        return Err("InvalidBBox: region_bbox coordinates must be finite".to_string());
    }
    Ok([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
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
    fn validators_reject_invalid_values() {
        assert!(validate_domain("bogus").is_err());
        assert_eq!(validate_domain("AEC").unwrap(), "aec");
        assert!(validate_theme("bogus").is_err());
        assert!(validate_theme("light").is_ok());
        assert!(validate_gap_tol(Some(-1.0)).is_err());
        assert!(validate_gap_tol(Some(f64::NAN)).is_err());
        assert!(validate_finite_nonneg("--tol", Some(f64::NAN)).is_err());
        assert!(validate_finite_nonneg("--min-area", Some(-0.1)).is_err());
        assert!(validate_min_score(1.5).is_err());
        assert!(validate_min_score(f64::NAN).is_err());
        assert!(validate_region_bbox((f64::NAN, 0.0, 10.0, 10.0)).is_err());
    }
}
