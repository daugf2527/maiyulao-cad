//! Domain-agnostic native Excel (`.xlsx`) workbook writer backed by `rust_xlsxwriter`.
//!
//! Provides a declarative multi-sheet builder (`export_xlsx_spec`) with live Excel formulas,
//! symbolic column-name template expansion (`"{Length} * {Height}"` -> `"=C3*D3"`), cached formula
//! results, auto-total footer rows, status-driven row highlighting, optional embedded images, and
//! atomic temp-file publishing. Also renders `StatsOutput` into a 3-sheet workbook for CLI
//! `measure --xlsx`.

use crate::error_classify::CadError;
use crate::StatsOutput;
use rust_xlsxwriter::{Color, Format, FormatAlign, FormatBorder, Formula, Image, Note, Workbook, Worksheet};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const MAX_SHEETS: usize = 64;
const MAX_COLS: usize = 256;
const MAX_ROWS_PER_SHEET: usize = 100_000;
const MAX_IMAGES_PER_SHEET: usize = 32;
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const HIGHLIGHT_FILL_RGB: u32 = 0xFFF9C4;
const HEADER_FILL_RGB: u32 = 0xD9E2F3;
const HEADER_FONT_RGB: u32 = 0x1F3864;
const TITLE_FILL_RGB: u32 = 0xEDF2FA;
const SUBTITLE_FILL_RGB: u32 = 0xF7F9FC;
const SUBTITLE_FONT_RGB: u32 = 0x595959;
const TOTAL_FILL_RGB: u32 = 0xF2F4F8;
const GRID_BORDER_RGB: u32 = 0xD9D9D9;
const DEFAULT_HIGHLIGHT_STATUSES: &[&str] = &[
    "pending",
    "warn",
    "warning",
    "unverified",
    "uncalibrated",
    "\u{5f85}\u{6838}\u{5b9e}",
];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum CellRole {
    Data,
    Header,
    Total,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum TextAlign {
    Auto,
    Left,
    Center,
    Right,
}

impl TextAlign {
    fn from_opt(raw: Option<&str>) -> Result<Self, CadError> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None => Ok(Self::Auto),
            Some(s) if s.eq_ignore_ascii_case("left") => Ok(Self::Left),
            Some(s) if s.eq_ignore_ascii_case("center") => Ok(Self::Center),
            Some(s) if s.eq_ignore_ascii_case("right") => Ok(Self::Right),
            Some(other) => Err(CadError::invalid_args(format!(
                "exportXlsx invalid alignment '{other}' (expected left, center, or right)"
            ))),
        }
    }

    fn to_xlsx(self) -> FormatAlign {
        match self {
            Self::Auto => FormatAlign::General,
            Self::Left => FormatAlign::Left,
            Self::Center => FormatAlign::Center,
            Self::Right => FormatAlign::Right,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct StyleKey {
    role: CellRole,
    align: TextAlign,
    num_format: Option<String>,
    bg_rgb: Option<u32>,
    bold: bool,
    wrap: bool,
}

struct StyleCache {
    formats: HashMap<StyleKey, Format>,
}

impl StyleCache {
    fn new() -> Self {
        Self {
            formats: HashMap::new(),
        }
    }

    fn get(&mut self, key: &StyleKey) -> &Format {
        self.formats.entry(key.clone()).or_insert_with(|| build_format(key))
    }
}

fn build_format(key: &StyleKey) -> Format {
    let mut fmt = Format::new();
    match key.role {
        CellRole::Header => {
            fmt = fmt
                .set_bold()
                .set_font_color(Color::RGB(HEADER_FONT_RGB))
                .set_background_color(Color::RGB(HEADER_FILL_RGB))
                .set_border(FormatBorder::Thin)
                .set_border_color(Color::RGB(0xB4C6E7))
                .set_align(FormatAlign::VerticalCenter)
                .set_text_wrap();
        }
        CellRole::Total => {
            fmt = fmt
                .set_bold()
                .set_background_color(Color::RGB(key.bg_rgb.unwrap_or(TOTAL_FILL_RGB)))
                .set_border_top(FormatBorder::Thin)
                .set_border_bottom(FormatBorder::Double)
                .set_border_left(FormatBorder::Thin)
                .set_border_right(FormatBorder::Thin)
                .set_border_color(Color::RGB(HEADER_FONT_RGB))
                .set_align(FormatAlign::VerticalCenter);
        }
        CellRole::Data => {
            fmt = fmt
                .set_border(FormatBorder::Thin)
                .set_border_color(Color::RGB(GRID_BORDER_RGB))
                .set_align(FormatAlign::VerticalCenter);
            if let Some(rgb) = key.bg_rgb {
                fmt = fmt.set_background_color(Color::RGB(rgb));
            }
            if key.bold {
                fmt = fmt.set_bold();
            }
        }
    }
    if key.role == CellRole::Total && key.bg_rgb.is_some() {
        if let Some(rgb) = key.bg_rgb {
            fmt = fmt.set_background_color(Color::RGB(rgb));
        }
    }
    if key.wrap {
        fmt = fmt.set_text_wrap();
    }
    if key.align != TextAlign::Auto {
        fmt = fmt.set_align(key.align.to_xlsx());
    }
    if let Some(nf) = &key.num_format {
        fmt = fmt.set_num_format(nf);
    }
    fmt
}

#[derive(Clone)]
struct ColumnDef {
    label: String,
    key: String,
    width: Option<f64>,
    num_format: Option<String>,
    align: TextAlign,
    row_formula: Option<String>,
    total: Option<String>,
}

struct SheetStats {
    name: String,
    rows_written: usize,
    formula_cells: usize,
    highlighted_rows: usize,
    images_embedded: usize,
}

struct CellWriteCtx<'a> {
    row_0based: u32,
    col_0based: u16,
    role: CellRole,
    row_highlighted: bool,
    col_def: &'a ColumnDef,
    col_lookup: &'a BTreeMap<String, u16>,
}

struct CellCounters {
    formula_cells: usize,
}

#[derive(Default)]
struct CellOverrides<'a> {
    bg_rgb: Option<u32>,
    num_format: Option<&'a str>,
    align: Option<TextAlign>,
    bold: bool,
}

struct RowWriteContext<'a> {
    row_idx: u32,
    role: CellRole,
    apply_col_row_formula: bool,
    headers: &'a [ColumnDef],
    col_lookup: &'a BTreeMap<String, u16>,
    highlight_tokens: &'a BTreeSet<String>,
    styles: &'a mut StyleCache,
    col_widths: &'a mut [f64],
}

struct CellWriterState<'a> {
    styles: &'a mut StyleCache,
    counters: &'a mut CellCounters,
}

/// Export a declarative multi-sheet Excel `.xlsx` workbook atomically.
pub fn export_xlsx_spec(
    out_path: &Path,
    spec: &Value,
    resolve_image: impl Fn(&str) -> Result<PathBuf, CadError>,
) -> Result<Value, CadError> {
    crate::cache_version::check_cancelled_typed()?;
    validate_xlsx_out_path(out_path)?;
    let obj = spec.as_object().ok_or_else(|| {
        CadError::invalid_args("exportXlsx(outPath, spec) requires a spec object")
    })?;
    let sheets = obj
        .get("sheets")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            CadError::invalid_args("exportXlsx spec requires a non-empty `sheets` array")
        })?;
    if sheets.len() > MAX_SHEETS {
        return Err(CadError::invalid_args(format!(
            "exportXlsx exceeds maximum sheet count ({MAX_SHEETS})"
        )));
    }
    let workbook_highlights = parse_highlight_tokens(obj.get("highlight_values"))?;

    let mut workbook = Workbook::new();
    let mut used_names = BTreeSet::new();
    let mut sheet_reports = Vec::with_capacity(sheets.len());
    for sheet_val in sheets {
        crate::cache_version::check_cancelled_typed()?;
        let stats = write_sheet_from_spec(
            &mut workbook,
            sheet_val,
            &mut used_names,
            &workbook_highlights,
            &resolve_image,
        )?;
        sheet_reports.push(stats);
    }

    let bytes = workbook
        .save_to_buffer()
        .map_err(|e| CadError::runtime(format!("Failed encoding XLSX workbook: {e}")))?;
    write_atomic_bytes(out_path, &bytes)?;

    let sheets_json: Vec<Value> = sheet_reports
        .iter()
        .map(|s| {
            json!({
                "name": s.name,
                "rows_written": s.rows_written,
                "formula_cells": s.formula_cells,
                "highlighted_rows": s.highlighted_rows,
                "images_embedded": s.images_embedded,
            })
        })
        .collect();
    Ok(json!({
        "ok": true,
        "out_path": out_path.to_string_lossy(),
        "bytes_written": bytes.len(),
        "sheet_count": sheet_reports.len(),
        "sheets": sheets_json,
    }))
}

fn validate_xlsx_out_path(out_path: &Path) -> Result<(), CadError> {
    if out_path.as_os_str().is_empty() {
        return Err(CadError::invalid_args("exportXlsx output path must not be empty"));
    }
    if out_path.is_dir() {
        return Err(CadError::invalid_args(format!(
            "exportXlsx output path is a directory: {}",
            out_path.display()
        )));
    }
    let is_xlsx = out_path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("xlsx"));
    if !is_xlsx {
        return Err(CadError::invalid_args(format!(
            "exportXlsx output path must end with .xlsx: {}",
            out_path.display()
        )));
    }
    Ok(())
}

fn write_atomic_bytes(out_path: &Path, bytes: &[u8]) -> Result<(), CadError> {
    let parent = match out_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent).map_err(|e| {
        CadError::io(
            format!("Failed creating parent directory for {}", out_path.display()),
            &e,
        )
    })?;
    let mut tmp = NamedTempFile::new_in(parent).map_err(|e| {
        CadError::io(format!("Failed staging {}", out_path.display()), &e)
    })?;
    use std::io::Write;
    tmp.write_all(bytes)
        .and_then(|_| tmp.flush())
        .map_err(|e| CadError::io(format!("Failed writing {}", out_path.display()), &e))?;
    crate::cache_version::check_cancelled_typed()?;
    crate::cache_version::persist_temp_path_with_umask(tmp.into_temp_path(), out_path)
        .map_err(|e| CadError::runtime(format!("Failed publishing {}: {}", out_path.display(), e.error)))
}

fn parse_highlight_tokens(val: Option<&Value>) -> Result<BTreeSet<String>, CadError> {
    match val {
        None | Some(Value::Null) => Ok(DEFAULT_HIGHLIGHT_STATUSES
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect()),
        Some(Value::Array(arr)) => {
            let mut out = BTreeSet::new();
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    CadError::invalid_args("exportXlsx highlight_values entries must be strings")
                })?;
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    out.insert(trimmed.to_ascii_lowercase());
                }
            }
            Ok(out)
        }
        Some(_) => Err(CadError::invalid_args(
            "exportXlsx highlight_values must be an array of strings",
        )),
    }
}

fn parse_hex_rgb(raw: &str) -> Result<u32, CadError> {
    let trimmed = raw.trim().strip_prefix('#').unwrap_or_else(|| raw.trim());
    if trimmed.len() != 6 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CadError::invalid_args(format!(
            "exportXlsx invalid hex color '{raw}' (expected #RRGGBB)"
        )));
    }
    u32::from_str_radix(trimmed, 16)
        .map_err(|_| CadError::invalid_args(format!("exportXlsx invalid hex color '{raw}'")))
}

fn excel_col_name(mut col_0based: u16) -> String {
    let mut chars = Vec::with_capacity(3);
    loop {
        let rem = (col_0based % 26) as u8;
        chars.push((b'A' + rem) as char);
        if col_0based < 26 {
            break;
        }
        col_0based = col_0based / 26 - 1;
    }
    chars.into_iter().rev().collect()
}

fn cjk_visual_width(text: &str) -> f64 {
    text.chars()
        .map(|ch| if ch as u32 > 0x00FF { 2.0 } else { 1.0 })
        .sum::<f64>()
}

fn truncate_utf16(s: &str, max_units: usize) -> &str {
    let mut units = 0usize;
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = units + ch.len_utf16();
        if next > max_units {
            break;
        }
        units = next;
        end = idx + ch.len_utf8();
    }
    &s[..end]
}

fn sanitize_sheet_name(raw: &str, used_lower: &mut BTreeSet<String>) -> Result<String, CadError> {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|ch| match ch {
            ':' | '\\' | '/' | '?' | '*' | '[' | ']' => '_',
            _ => ch,
        })
        .collect();
    let cleaned = cleaned.trim_matches('\'').trim();
    if cleaned.is_empty() {
        return Err(CadError::invalid_args(
            "exportXlsx sheet name cannot be empty after removing illegal Excel characters (: \\ / ? * [ ] ')",
        ));
    }
    let base = truncate_utf16(cleaned, 31);
    if used_lower.insert(base.to_ascii_lowercase()) {
        return Ok(base.to_owned());
    }
    for n in 2..=999usize {
        let suffix = format!(" ({n})");
        let suffix_units = suffix.encode_utf16().count();
        let prefix = truncate_utf16(base, 31usize.saturating_sub(suffix_units));
        let candidate = format!("{prefix}{suffix}");
        if used_lower.insert(candidate.to_ascii_lowercase()) {
            return Ok(candidate);
        }
    }
    Err(CadError::invalid_args("exportXlsx duplicate sheet name overflow"))
}

fn parse_headers(raw_headers: &Value) -> Result<(Vec<ColumnDef>, BTreeMap<String, u16>), CadError> {
    let arr = raw_headers
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            CadError::invalid_args("exportXlsx sheet requires a non-empty `headers` array")
        })?;
    if arr.len() > MAX_COLS {
        return Err(CadError::invalid_args(format!(
            "exportXlsx exceeds maximum columns ({MAX_COLS})"
        )));
    }
    let mut defs = Vec::with_capacity(arr.len());
    let mut lookup = BTreeMap::new();
    for (idx, item) in arr.iter().enumerate() {
        let col = parse_single_header(item, idx)?;
        let col_u16 = idx as u16;
        if !col.key.is_empty() {
            lookup.entry(col.key.clone()).or_insert(col_u16);
        }
        lookup.entry(col.label.clone()).or_insert(col_u16);
        defs.push(col);
    }
    Ok((defs, lookup))
}

fn parse_single_header(item: &Value, idx: usize) -> Result<ColumnDef, CadError> {
    if let Some(s) = item.as_str() {
        let label = s.trim();
        if label.is_empty() {
            return Err(CadError::invalid_args(format!(
                "exportXlsx header[{idx}] string must not be empty"
            )));
        }
        return Ok(ColumnDef {
            label: label.to_owned(),
            key: label.to_owned(),
            width: None,
            num_format: None,
            align: TextAlign::Auto,
            row_formula: None,
            total: None,
        });
    }
    let obj = item.as_object().ok_or_else(|| {
        CadError::invalid_args(format!(
            "exportXlsx header[{idx}] must be a string or column spec object"
        ))
    })?;
    let label = obj
        .get("label")
        .or_else(|| obj.get("key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CadError::invalid_args(format!(
                "exportXlsx header[{idx}] object requires non-empty `label` or `key`"
            ))
        })?
        .to_owned();
    let key = obj
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&label)
        .to_owned();
    let width = match obj.get("width") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let w = v.as_f64().filter(|x| x.is_finite() && *x > 0.0).ok_or_else(|| {
                CadError::invalid_args(format!("exportXlsx header[{idx}].width must be > 0"))
            })?;
            Some(w.min(120.0))
        }
    };
    let num_format = obj
        .get("num_format")
        .and_then(Value::as_str)
        .map(|s| s.to_owned());
    let align = TextAlign::from_opt(obj.get("align").and_then(Value::as_str))?;
    let row_formula = obj
        .get("row_formula")
        .and_then(Value::as_str)
        .map(|s| s.to_owned());
    let total = obj
        .get("total")
        .and_then(Value::as_str)
        .map(|s| s.to_owned());
    Ok(ColumnDef {
        label,
        key,
        width,
        num_format,
        align,
        row_formula,
        total,
    })
}

/// Expand symbolic column placeholders like `{Length}` / `{净高}` inside an Excel formula
/// into concrete `A1` coordinates for `row_1based`, preserving string literals `"..."` and
/// quoted sheet references `'Sheet'!A1`.
fn expand_symbolic_formula(
    template: &str,
    col_lookup: &BTreeMap<String, u16>,
    row_1based: u32,
) -> Result<String, CadError> {
    let trimmed = template.trim();
    let body = trimmed.strip_prefix('=').unwrap_or(trimmed).trim_start();
    if body.is_empty() {
        return Err(CadError::invalid_args("exportXlsx formula must not be empty"));
    }
    let mut out = String::with_capacity(body.len() + 16);
    let mut chars = body.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch == '"' || ch == '\'' {
            let quote = ch;
            out.push(ch);
            while let Some((_, qch)) = chars.next() {
                out.push(qch);
                if qch == quote {
                    if chars.peek().is_some_and(|&(_, nxt)| nxt == quote) {
                        if let Some((_, esc)) = chars.next() {
                            out.push(esc);
                        }
                        continue;
                    }
                    break;
                }
            }
            continue;
        }
        if ch == '{' {
            let start = idx + ch.len_utf8();
            let mut end = None;
            for (cidx, cch) in chars.by_ref() {
                if cch == '}' {
                    end = Some(cidx);
                    break;
                }
            }
            let end_idx = end.ok_or_else(|| {
                CadError::invalid_args(format!(
                    "exportXlsx unclosed '{{' placeholder in formula '{template}'"
                ))
            })?;
            let token = body[start..end_idx].trim();
            let col = col_lookup.get(token).copied().ok_or_else(|| {
                let avail: Vec<&str> = col_lookup.keys().map(String::as_str).collect();
                CadError::invalid_args(format!(
                    "exportXlsx unknown column placeholder '{{{token}}}' in formula '{template}' (available: {})",
                    avail.join(", ")
                ))
            })?;
            out.push_str(&excel_col_name(col));
            out.push_str(&row_1based.to_string());
            continue;
        }
        out.push(ch);
    }
    Ok(out)
}

fn write_sheet_from_spec(
    workbook: &mut Workbook,
    sheet_val: &Value,
    used_names: &mut BTreeSet<String>,
    workbook_highlights: &BTreeSet<String>,
    resolve_image: &impl Fn(&str) -> Result<PathBuf, CadError>,
) -> Result<SheetStats, CadError> {
    let obj = sheet_val.as_object().ok_or_else(|| {
        CadError::invalid_args("exportXlsx each item in `sheets` must be an object")
    })?;
    let raw_name = obj
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| CadError::invalid_args("exportXlsx sheet requires string `name`"))?;
    let sheet_name = sanitize_sheet_name(raw_name, used_names)?;
    let (headers, col_lookup) = parse_headers(
        obj.get("headers")
            .ok_or_else(|| CadError::invalid_args("exportXlsx sheet requires `headers`"))?,
    )?;
    let rows = obj
        .get("rows")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if rows.len() > MAX_ROWS_PER_SHEET {
        return Err(CadError::invalid_args(format!(
            "exportXlsx sheet '{sheet_name}' exceeds maximum rows ({MAX_ROWS_PER_SHEET})"
        )));
    }
    let freeze = obj.get("freeze_header").and_then(Value::as_bool).unwrap_or(true);
    let auto_filter = obj.get("auto_filter").and_then(Value::as_bool).unwrap_or(false);
    let sheet_highlights = match obj.get("highlight_values") {
        None => workbook_highlights.clone(),
        Some(v) => parse_highlight_tokens(Some(v))?,
    };
    let want_auto_total = obj
        .get("auto_totals")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| headers.iter().any(|h| h.total.is_some()));

    let worksheet = workbook.add_worksheet();
    worksheet
        .set_name(&sheet_name)
        .map_err(|e| CadError::runtime(format!("Failed setting sheet name '{sheet_name}': {e}")))?;

    let mut styles = StyleCache::new();
    let mut col_widths: Vec<f64> = headers
        .iter()
        .map(|h| h.width.unwrap_or_else(|| (cjk_visual_width(&h.label) + 4.0).clamp(10.0, 54.0)))
        .collect();
    apply_col_width_overrides(obj.get("col_widths"), &mut col_widths)?;

    let header_row = write_sheet_banners(worksheet, obj, headers.len() as u16)?;
    write_header_row(worksheet, header_row, &headers, &mut styles)?;

    let mut sheet_body = SheetBodyOpts {
        header_row,
        headers: &headers,
        col_lookup: &col_lookup,
        highlight_tokens: &sheet_highlights,
        want_auto_total,
    };
    let (rows_written, formula_cells, highlighted_rows) = write_sheet_body_rows(
        worksheet,
        obj,
        &mut sheet_body,
        &mut styles,
        &mut col_widths,
    )?;

    let layout_opts = SheetLayoutOpts {
        header_row,
        data_len: rows.len() as u32,
        freeze,
        auto_filter,
    };
    finalize_sheet_layout(worksheet, &headers, &col_widths, &layout_opts)?;
    let images_embedded = embed_sheet_images(worksheet, obj.get("images"), resolve_image)?;

    Ok(SheetStats {
        name: sheet_name,
        rows_written,
        formula_cells,
        highlighted_rows,
        images_embedded,
    })
}

struct SheetBodyOpts<'a> {
    header_row: u32,
    headers: &'a [ColumnDef],
    col_lookup: &'a BTreeMap<String, u16>,
    highlight_tokens: &'a BTreeSet<String>,
    want_auto_total: bool,
}

fn write_sheet_body_rows(
    worksheet: &mut Worksheet,
    obj: &Map<String, Value>,
    opts: &mut SheetBodyOpts<'_>,
    styles: &mut StyleCache,
    col_widths: &mut [f64],
) -> Result<(usize, usize, usize), CadError> {
    let rows = obj
        .get("rows")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut row_cursor = opts.header_row + 1;
    let data_start_1based = row_cursor + 1;
    let mut highlighted_rows = 0usize;
    let mut formula_cells = 0usize;
    for row_val in rows {
        crate::cache_version::check_cancelled_typed()?;
        let mut ctx = RowWriteContext {
            row_idx: row_cursor,
            role: CellRole::Data,
            apply_col_row_formula: true,
            headers: opts.headers,
            col_lookup: opts.col_lookup,
            highlight_tokens: opts.highlight_tokens,
            styles,
            col_widths,
        };
        let (hi, formulas) = write_sheet_row(worksheet, row_val, &mut ctx)?;
        if hi {
            highlighted_rows += 1;
        }
        formula_cells += formulas;
        row_cursor += 1;
    }
    let data_end_1based = (!rows.is_empty()).then_some(row_cursor);
    let mut footer_written = 0usize;
    if opts.want_auto_total && opts.headers.iter().any(|h| h.total.is_some()) {
        let mut ctx = RowWriteContext {
            row_idx: row_cursor,
            role: CellRole::Total,
            apply_col_row_formula: false,
            headers: opts.headers,
            col_lookup: opts.col_lookup,
            highlight_tokens: opts.highlight_tokens,
            styles,
            col_widths,
        };
        formula_cells += write_auto_total_row(
            worksheet,
            &mut ctx,
            data_start_1based,
            data_end_1based,
        )?;
        row_cursor += 1;
        footer_written += 1;
    }
    if let Some(summary_rows) = obj.get("summary_rows").and_then(Value::as_array) {
        for srow in summary_rows {
            let mut ctx = RowWriteContext {
                row_idx: row_cursor,
                role: CellRole::Total,
                apply_col_row_formula: false,
                headers: opts.headers,
                col_lookup: opts.col_lookup,
                highlight_tokens: opts.highlight_tokens,
                styles,
                col_widths,
            };
            let (hi, formulas) = write_sheet_row(worksheet, srow, &mut ctx)?;
            if hi {
                highlighted_rows += 1;
            }
            formula_cells += formulas;
            row_cursor += 1;
            footer_written += 1;
        }
    }
    Ok((rows.len() + footer_written, formula_cells, highlighted_rows))
}

struct SheetLayoutOpts {
    header_row: u32,
    data_len: u32,
    freeze: bool,
    auto_filter: bool,
}

fn finalize_sheet_layout(
    worksheet: &mut Worksheet,
    headers: &[ColumnDef],
    col_widths: &[f64],
    opts: &SheetLayoutOpts,
) -> Result<(), CadError> {
    if opts.freeze {
        worksheet
            .set_freeze_panes(opts.header_row + 1, 0)
            .map_err(|e| CadError::runtime(format!("Failed setting freeze panes: {e}")))?;
    }
    if opts.auto_filter && !headers.is_empty() {
        let last_filter_row = opts.header_row + opts.data_len;
        worksheet
            .autofilter(opts.header_row, 0, last_filter_row, (headers.len() - 1) as u16)
            .map_err(|e| CadError::runtime(format!("Failed setting autofilter: {e}")))?;
    }
    for (idx, width) in col_widths.iter().enumerate() {
        let final_w = headers[idx].width.unwrap_or_else(|| width.clamp(10.0, 56.0));
        worksheet
            .set_column_width(idx as u16, final_w)
            .map_err(|e| CadError::runtime(format!("Failed setting column width: {e}")))?;
    }
    Ok(())
}

fn apply_col_width_overrides(
    raw_widths: Option<&Value>,
    col_widths: &mut [f64],
) -> Result<(), CadError> {
    let Some(arr) = raw_widths else {
        return Ok(());
    };
    let list = arr.as_array().ok_or_else(|| {
        CadError::invalid_args("exportXlsx col_widths must be an array of positive numbers")
    })?;
    for (idx, v) in list.iter().enumerate() {
        if idx >= col_widths.len() {
            break;
        }
        if let Some(w) = v.as_f64() {
            if !w.is_finite() || w <= 0.0 {
                return Err(CadError::invalid_args(
                    "exportXlsx col_widths entries must be finite positive numbers",
                ));
            }
            col_widths[idx] = w.min(120.0);
        }
    }
    Ok(())
}

fn write_sheet_banners(
    worksheet: &mut Worksheet,
    obj: &Map<String, Value>,
    col_count: u16,
) -> Result<u32, CadError> {
    let mut row = 0u32;
    let last_col = col_count.saturating_sub(1);
    if let Some(title) = obj.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        let fmt = Format::new()
            .set_bold()
            .set_font_size(12.5)
            .set_font_color(Color::RGB(HEADER_FONT_RGB))
            .set_background_color(Color::RGB(TITLE_FILL_RGB))
            .set_align(FormatAlign::Left)
            .set_align(FormatAlign::VerticalCenter);
        if last_col > 0 {
            worksheet
                .merge_range(row, 0, row, last_col, title, &fmt)
                .map_err(|e| CadError::runtime(format!("Failed writing sheet title: {e}")))?;
        } else {
            worksheet
                .write_string_with_format(row, 0, title, &fmt)
                .map_err(|e| CadError::runtime(format!("Failed writing sheet title: {e}")))?;
        }
        worksheet
            .set_row_height(row, 24.0)
            .map_err(|e| CadError::runtime(format!("Failed setting title row height: {e}")))?;
        row += 1;
    }
    let subtitle = obj
        .get("subtitle")
        .or_else(|| obj.get("note"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(sub) = subtitle {
        let fmt = Format::new()
            .set_italic()
            .set_font_size(9.5)
            .set_font_color(Color::RGB(SUBTITLE_FONT_RGB))
            .set_background_color(Color::RGB(SUBTITLE_FILL_RGB))
            .set_align(FormatAlign::Left)
            .set_align(FormatAlign::VerticalCenter)
            .set_text_wrap();
        if last_col > 0 {
            worksheet
                .merge_range(row, 0, row, last_col, sub, &fmt)
                .map_err(|e| CadError::runtime(format!("Failed writing sheet subtitle: {e}")))?;
        } else {
            worksheet
                .write_string_with_format(row, 0, sub, &fmt)
                .map_err(|e| CadError::runtime(format!("Failed writing sheet subtitle: {e}")))?;
        }
        worksheet
            .set_row_height(row, 20.0)
            .map_err(|e| CadError::runtime(format!("Failed setting subtitle row height: {e}")))?;
        row += 1;
    }
    Ok(row)
}

fn write_header_row(
    worksheet: &mut Worksheet,
    header_row: u32,
    headers: &[ColumnDef],
    styles: &mut StyleCache,
) -> Result<(), CadError> {
    let key = StyleKey {
        role: CellRole::Header,
        align: TextAlign::Center,
        num_format: None,
        bg_rgb: None,
        bold: true,
        wrap: true,
    };
    let fmt = styles.get(&key);
    for (col_idx, h) in headers.iter().enumerate() {
        worksheet
            .write_string_with_format(header_row, col_idx as u16, &h.label, fmt)
            .map_err(|e| CadError::runtime(format!("Failed writing header '{}': {e}", h.label)))?;
    }
    worksheet
        .set_row_height(header_row, 24.0)
        .map_err(|e| CadError::runtime(format!("Failed setting header row height: {e}")))?;
    Ok(())
}

fn extract_row_cells(
    row_val: &Value,
    headers: &[ColumnDef],
    highlight_tokens: &BTreeSet<String>,
) -> Result<(Vec<Value>, bool), CadError> {
    if let Some(arr) = row_val.as_array() {
        let mut cells = Vec::with_capacity(headers.len());
        let mut auto_hi = false;
        for col_idx in 0..headers.len() {
            let v = arr.get(col_idx).cloned().unwrap_or(Value::Null);
            if cell_triggers_highlight(&v, highlight_tokens) {
                auto_hi = true;
            }
            cells.push(v);
        }
        return Ok((cells, auto_hi));
    }
    if let Some(obj) = row_val.as_object() {
        let mut row_hi = obj
            .get("_highlight")
            .or_else(|| obj.get("highlight"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut cells = Vec::with_capacity(headers.len());
        for col in headers {
            let v = obj
                .get(&col.key)
                .or_else(|| obj.get(&col.label))
                .cloned()
                .unwrap_or(Value::Null);
            if cell_triggers_highlight(&v, highlight_tokens) {
                row_hi = true;
            }
            cells.push(v);
        }
        return Ok((cells, row_hi));
    }
    Err(CadError::invalid_args(
        "exportXlsx each row must be a JSON array or object matching column keys",
    ))
}

fn cell_triggers_highlight(val: &Value, tokens: &BTreeSet<String>) -> bool {
    if let Some(s) = val.as_str() {
        return !tokens.is_empty() && tokens.contains(&s.trim().to_ascii_lowercase());
    }
    if let Some(obj) = val.as_object() {
        if obj.get("highlight").and_then(Value::as_bool) == Some(true) {
            return true;
        }
        if let Some(s) = obj.get("v").and_then(Value::as_str) {
            return !tokens.is_empty() && tokens.contains(&s.trim().to_ascii_lowercase());
        }
    }
    false
}

fn write_sheet_row(
    worksheet: &mut Worksheet,
    row_val: &Value,
    ctx: &mut RowWriteContext<'_>,
) -> Result<(bool, usize), CadError> {
    let (cells, row_hi) = extract_row_cells(row_val, ctx.headers, ctx.highlight_tokens)?;
    let mut counters = CellCounters { formula_cells: 0 };
    let mut state = CellWriterState {
        styles: ctx.styles,
        counters: &mut counters,
    };
    for (col_idx, cell_val) in cells.iter().enumerate() {
        let col_def = &ctx.headers[col_idx];
        let effective = if cell_val.is_null() && ctx.apply_col_row_formula {
            if let Some(tmpl) = &col_def.row_formula {
                json!({ "f": tmpl })
            } else {
                Value::Null
            }
        } else {
            cell_val.clone()
        };
        let cctx = CellWriteCtx {
            row_0based: ctx.row_idx,
            col_0based: col_idx as u16,
            role: ctx.role,
            row_highlighted: row_hi,
            col_def,
            col_lookup: ctx.col_lookup,
        };
        let est_width = write_single_cell(worksheet, &effective, &cctx, &mut state)?;
        if est_width > ctx.col_widths[col_idx] {
            ctx.col_widths[col_idx] = est_width;
        }
    }
    Ok((row_hi, counters.formula_cells))
}

fn write_single_cell(
    worksheet: &mut Worksheet,
    cell: &Value,
    ctx: &CellWriteCtx<'_>,
    state: &mut CellWriterState<'_>,
) -> Result<f64, CadError> {
    let default_bg = ctx.row_highlighted.then_some(HIGHLIGHT_FILL_RGB);
    if cell.is_null() {
        let key = StyleKey {
            role: ctx.role,
            align: ctx.col_def.align,
            num_format: ctx.col_def.num_format.clone(),
            bg_rgb: default_bg,
            bold: false,
            wrap: false,
        };
        worksheet
            .write_blank(ctx.row_0based, ctx.col_0based, state.styles.get(&key))
            .map_err(|e| CadError::runtime(format!("Failed writing blank cell: {e}")))?;
        return Ok(10.0);
    }
    if let Some(b) = cell.as_bool() {
        let key = StyleKey {
            role: ctx.role,
            align: ctx.col_def.align,
            num_format: ctx.col_def.num_format.clone(),
            bg_rgb: default_bg,
            bold: false,
            wrap: false,
        };
        worksheet
            .write_boolean_with_format(ctx.row_0based, ctx.col_0based, b, state.styles.get(&key))
            .map_err(|e| CadError::runtime(format!("Failed writing boolean cell: {e}")))?;
        return Ok(10.0);
    }
    if let Some(n) = cell.as_f64() {
        if !n.is_finite() {
            return Err(CadError::invalid_args("exportXlsx cell number must be finite"));
        }
        let key = StyleKey {
            role: ctx.role,
            align: ctx.col_def.align,
            num_format: ctx.col_def.num_format.clone(),
            bg_rgb: default_bg,
            bold: false,
            wrap: false,
        };
        worksheet
            .write_number_with_format(ctx.row_0based, ctx.col_0based, n, state.styles.get(&key))
            .map_err(|e| CadError::runtime(format!("Failed writing numeric cell: {e}")))?;
        return Ok((format!("{n}").len() as f64 + 3.0).clamp(10.0, 24.0));
    }
    if let Some(s) = cell.as_str() {
        let ov = CellOverrides {
            bg_rgb: default_bg,
            ..Default::default()
        };
        if s.trim_start().starts_with('=') {
            let finput = FormulaInput { raw: s, cached: None };
            return write_formula_cell(worksheet, &finput, ctx, &ov, state);
        }
        return write_text_cell(worksheet, s, ctx, &ov, state.styles);
    }
    if let Some(obj) = cell.as_object() {
        let ov = CellOverrides {
            bg_rgb: default_bg,
            ..Default::default()
        };
        return write_structured_cell(worksheet, obj, ctx, &ov, state);
    }
    Err(CadError::invalid_args(
        "exportXlsx cell value must be string, number, boolean, null, or { v, f, ... } object",
    ))
}

struct FormulaInput<'a> {
    raw: &'a str,
    cached: Option<&'a Value>,
}

fn write_text_cell(
    worksheet: &mut Worksheet,
    text: &str,
    ctx: &CellWriteCtx<'_>,
    ov: &CellOverrides<'_>,
    styles: &mut StyleCache,
) -> Result<f64, CadError> {
    let wrap = text.contains('\n');
    let key = StyleKey {
        role: ctx.role,
        align: ov.align.unwrap_or(ctx.col_def.align),
        num_format: ov
            .num_format
            .map(str::to_owned)
            .or_else(|| ctx.col_def.num_format.clone()),
        bg_rgb: ov.bg_rgb,
        bold: ov.bold,
        wrap,
    };
    worksheet
        .write_string_with_format(ctx.row_0based, ctx.col_0based, text, styles.get(&key))
        .map_err(|e| CadError::runtime(format!("Failed writing text cell: {e}")))?;
    let max_line = text.lines().map(cjk_visual_width).fold(0.0_f64, f64::max);
    Ok((max_line + 3.0).clamp(10.0, 56.0))
}

fn write_formula_cell(
    worksheet: &mut Worksheet,
    input: &FormulaInput<'_>,
    ctx: &CellWriteCtx<'_>,
    ov: &CellOverrides<'_>,
    state: &mut CellWriterState<'_>,
) -> Result<f64, CadError> {
    let expanded = expand_symbolic_formula(input.raw, ctx.col_lookup, ctx.row_0based + 1)?;
    let mut formula = Formula::new(expanded);
    let mut est_w = 14.0_f64;
    if let Some(cv) = input.cached.filter(|v| !v.is_null()) {
        let cached_s = match cv {
            Value::Number(n) => {
                let s = n.to_string();
                est_w = est_w.max(s.len() as f64 + 3.0);
                s
            }
            Value::String(s) => {
                est_w = est_w.max(cjk_visual_width(s) + 3.0);
                s.clone()
            }
            Value::Bool(true) => "TRUE".to_owned(),
            Value::Bool(false) => "FALSE".to_owned(),
            other => other.to_string(),
        };
        formula = formula.set_result(cached_s);
    }
    let key = StyleKey {
        role: ctx.role,
        align: ov.align.unwrap_or(ctx.col_def.align),
        num_format: ov
            .num_format
            .map(str::to_owned)
            .or_else(|| ctx.col_def.num_format.clone()),
        bg_rgb: ov.bg_rgb,
        bold: ov.bold,
        wrap: false,
    };
    worksheet
        .write_formula_with_format(
            ctx.row_0based,
            ctx.col_0based,
            formula,
            state.styles.get(&key),
        )
        .map_err(|e| CadError::runtime(format!("Failed writing formula cell: {e}")))?;
    state.counters.formula_cells += 1;
    Ok(est_w.clamp(12.0, 48.0))
}

fn write_structured_cell(
    worksheet: &mut Worksheet,
    obj: &Map<String, Value>,
    ctx: &CellWriteCtx<'_>,
    base_ov: &CellOverrides<'_>,
    state: &mut CellWriterState<'_>,
) -> Result<f64, CadError> {
    let bg_rgb = match obj.get("bg_color").and_then(Value::as_str) {
        Some(hex) => Some(parse_hex_rgb(hex)?),
        None if obj.get("highlight").and_then(Value::as_bool) == Some(true) => {
            Some(HIGHLIGHT_FILL_RGB)
        }
        None => base_ov.bg_rgb,
    };
    let ov = CellOverrides {
        bg_rgb,
        num_format: obj.get("num_format").and_then(Value::as_str),
        align: obj
            .get("align")
            .and_then(Value::as_str)
            .map(|s| TextAlign::from_opt(Some(s)))
            .transpose()?,
        bold: obj.get("bold").and_then(Value::as_bool).unwrap_or(false),
    };
    if let Some(note_txt) = obj
        .get("comment")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let note = Note::new(note_txt);
        worksheet
            .insert_note(ctx.row_0based, ctx.col_0based, &note)
            .map_err(|e| CadError::runtime(format!("Failed attaching cell comment: {e}")))?;
    }
    if let Some(f_str) = obj.get("f").or_else(|| obj.get("formula")).and_then(Value::as_str) {
        let finput = FormulaInput {
            raw: f_str,
            cached: obj.get("v"),
        };
        return write_formula_cell(worksheet, &finput, ctx, &ov, state);
    }
    let val = obj.get("v").or_else(|| obj.get("text")).unwrap_or(&Value::Null);
    if let Some(s) = obj.get("text").and_then(Value::as_str).or_else(|| val.as_str()) {
        return write_text_cell(worksheet, s, ctx, &ov, state.styles);
    }
    if let Some(n) = val.as_f64() {
        if !n.is_finite() {
            return Err(CadError::invalid_args("exportXlsx cell.v number must be finite"));
        }
        let key = StyleKey {
            role: ctx.role,
            align: ov.align.unwrap_or(ctx.col_def.align),
            num_format: ov
                .num_format
                .map(str::to_owned)
                .or_else(|| ctx.col_def.num_format.clone()),
            bg_rgb: ov.bg_rgb,
            bold: ov.bold,
            wrap: false,
        };
        worksheet
            .write_number_with_format(ctx.row_0based, ctx.col_0based, n, state.styles.get(&key))
            .map_err(|e| CadError::runtime(format!("Failed writing cell.v number: {e}")))?;
        return Ok((format!("{n}").len() as f64 + 3.0).clamp(10.0, 24.0));
    }
    if let Some(b) = val.as_bool() {
        let key = StyleKey {
            role: ctx.role,
            align: ov.align.unwrap_or(ctx.col_def.align),
            num_format: ov
                .num_format
                .map(str::to_owned)
                .or_else(|| ctx.col_def.num_format.clone()),
            bg_rgb: ov.bg_rgb,
            bold: ov.bold,
            wrap: false,
        };
        worksheet
            .write_boolean_with_format(ctx.row_0based, ctx.col_0based, b, state.styles.get(&key))
            .map_err(|e| CadError::runtime(format!("Failed writing cell.v boolean: {e}")))?;
        return Ok(10.0);
    }
    write_single_cell(worksheet, val, ctx, state)
}

fn write_auto_total_row(
    worksheet: &mut Worksheet,
    ctx: &mut RowWriteContext<'_>,
    data_start_1based: u32,
    data_end_1based: Option<u32>,
) -> Result<usize, CadError> {
    let synthetic: Vec<Value> = ctx
        .headers
        .iter()
        .enumerate()
        .map(|(col_idx, h)| {
            let col_letter = excel_col_name(col_idx as u16);
            match h.total.as_deref().map(str::trim) {
                None => Value::Null,
                Some(spec) => build_total_cell_value(spec, &col_letter, data_start_1based, data_end_1based),
            }
        })
        .collect();
    let row_val = Value::Array(synthetic);
    let (_, formulas) = write_sheet_row(worksheet, &row_val, ctx)?;
    Ok(formulas)
}

fn build_total_cell_value(
    spec: &str,
    col_letter: &str,
    start_row: u32,
    end_row: Option<u32>,
) -> Value {
    let fn_name = match spec.to_ascii_lowercase().as_str() {
        "sum" => Some("SUM"),
        "avg" | "average" => Some("AVERAGE"),
        "count" => Some("COUNTA"),
        "min" => Some("MIN"),
        "max" => Some("MAX"),
        _ => None,
    };
    if let Some(excel_fn) = fn_name {
        return match end_row {
            Some(end) => json!(format!("={excel_fn}({col_letter}{start_row}:{col_letter}{end})")),
            None if matches!(excel_fn, "SUM" | "COUNTA") => json!(0),
            None => Value::Null,
        };
    }
    json!(spec)
}

fn embed_sheet_images(
    worksheet: &mut Worksheet,
    raw_images: Option<&Value>,
    resolve_image: &impl Fn(&str) -> Result<PathBuf, CadError>,
) -> Result<usize, CadError> {
    let Some(val) = raw_images else {
        return Ok(0);
    };
    let arr = val.as_array().ok_or_else(|| {
        CadError::invalid_args("exportXlsx sheet.images must be an array")
    })?;
    if arr.len() > MAX_IMAGES_PER_SHEET {
        return Err(CadError::invalid_args(format!(
            "exportXlsx exceeds maximum embedded images per sheet ({MAX_IMAGES_PER_SHEET})"
        )));
    }
    let mut embedded = 0usize;
    for (idx, item) in arr.iter().enumerate() {
        let obj = item.as_object().ok_or_else(|| {
            CadError::invalid_args(format!("exportXlsx image[{idx}] must be an object"))
        })?;
        let raw_path = obj
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| CadError::invalid_args(format!("exportXlsx image[{idx}].path required")))?;
        let resolved = resolve_image(raw_path)?;
        let bytes = read_bounded_bytes(&resolved, MAX_IMAGE_BYTES)?;
        let mut image = Image::new_from_buffer(&bytes).map_err(|e| {
            CadError::invalid_args(format!("Failed decoding image '{}': {e}", resolved.display()))
        })?;
        if let Some(sw) = obj.get("scale_width").and_then(Value::as_f64).filter(|x| x.is_finite() && *x > 0.0) {
            image = image.set_scale_width(sw);
        }
        if let Some(sh) = obj.get("scale_height").and_then(Value::as_f64).filter(|x| x.is_finite() && *x > 0.0) {
            image = image.set_scale_height(sh);
        }
        if let Some(alt) = obj.get("alt_text").and_then(Value::as_str) {
            image = image.set_alt_text(alt);
        }
        let row = obj.get("row").and_then(Value::as_u64).unwrap_or(0) as u32;
        let col = obj.get("col").and_then(Value::as_u64).unwrap_or(0) as u16;
        worksheet
            .insert_image(row, col, &image)
            .map_err(|e| CadError::runtime(format!("Failed inserting image into sheet: {e}")))?;
        embedded += 1;
    }
    Ok(embedded)
}

fn read_bounded_bytes(path: &Path, max_bytes: u64) -> Result<Vec<u8>, CadError> {
    let f = File::open(path).map_err(|e| {
        CadError::io(format!("Failed opening embedded image '{}'", path.display()), &e)
    })?;
    let mut buf = Vec::new();
    let mut limited = f.take(max_bytes.saturating_add(1));
    limited.read_to_end(&mut buf).map_err(|e| {
        CadError::io(format!("Failed reading embedded image '{}'", path.display()), &e)
    })?;
    if buf.len() as u64 > max_bytes {
        return Err(CadError::invalid_args(format!(
            "Embedded image '{}' exceeds limit ({} bytes)",
            path.display(),
            max_bytes
        )));
    }
    Ok(buf)
}

/// Export `StatsOutput` into a 3-sheet workbook (`Summary`, `Layers`, `Blocks`) with live
/// cross-sheet `=SUM(...)` totals and degraded/unverified status highlighting.
pub fn write_measure_stats_xlsx(
    out_path: &Path,
    stats: &StatsOutput,
    source_file: &str,
) -> Result<(), CadError> {
    let layers_start = 4usize; // row 1=title, row 2=subtitle, row 3=header -> row 4 first data row
    let layers_end = layers_start + stats.by_layer.len().saturating_sub(1);
    let blocks_start = 4usize;
    let blocks_end = blocks_start + stats.by_block.len().saturating_sub(1);

    let area_certainty_s = serde_json::to_value(stats.area_certainty)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{:?}", stats.area_certainty));

    let entities_formula = (!stats.by_layer.is_empty())
        .then(|| format!("=SUM(Layers!B{layers_start}:B{layers_end})"));
    let inserts_formula = (!stats.by_block.is_empty())
        .then(|| format!("=SUM(Blocks!B{blocks_start}:B{blocks_end})"));
    let length_formula = (!stats.by_layer.is_empty())
        .then(|| format!("=SUM(Layers!C{layers_start}:C{layers_end})"));

    let summary_rows = build_measure_summary_rows(
        stats,
        &area_certainty_s,
        entities_formula.as_deref(),
        inserts_formula.as_deref(),
        length_formula.as_deref(),
    );
    let layer_rows: Vec<Value> = stats
        .by_layer
        .iter()
        .map(|l| {
            let certainty = serde_json::to_value(l.area_certainty)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            let types_s = l
                .types
                .iter()
                .map(|(k, v)| format!("{k}:{v}"))
                .collect::<Vec<_>>()
                .join(", ");
            let hi = !matches!(certainty.as_str(), "exact" | "none" | "");
            json!({
                "layer": l.layer,
                "entity_count": l.entity_count,
                "total_length": l.total_length,
                "closed_area": l.closed_area,
                "area_certainty": certainty,
                "types": types_s,
                "_highlight": hi,
            })
        })
        .collect();
    let block_rows: Vec<Value> = stats
        .by_block
        .iter()
        .map(|b| {
            let attrs_s = b
                .sample_attribs
                .first()
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .unwrap_or_default();
            json!({
                "block": b.block,
                "count": b.count,
                "dynamic_count": b.dynamic_count,
                "layers": b.layers.join("; "),
                "sample_attribs": attrs_s,
            })
        })
        .collect();

    let subtitle = format!(
        "File: {source_file} | Layout: {} | Units: {} ({}) | Scale source: {}",
        stats.active_layout, stats.units.name, stats.units_source, stats.scale_source
    );
    let spec = json!({
        "sheets": [
            {
                "name": "Summary",
                "title": "CAD Quantity Summary",
                "subtitle": subtitle,
                "headers": [
                    { "label": "Metric", "key": "metric", "width": 28 },
                    { "label": "Value", "key": "value", "width": 20, "num_format": "#,##0.000" },
                    { "label": "Unit / Scope", "key": "unit", "width": 18 },
                    { "label": "Status", "key": "status", "width": 18 },
                    { "label": "Notes", "key": "notes", "width": 44 },
                ],
                "rows": summary_rows,
            },
            {
                "name": "Layers",
                "title": "Layer Breakdown",
                "subtitle": subtitle,
                "auto_filter": true,
                "headers": [
                    { "label": "Layer", "key": "layer", "total": "Total" },
                    { "label": "Entity Count", "key": "entity_count", "num_format": "#,##0", "total": "sum" },
                    { "label": "Total Length", "key": "total_length", "num_format": "#,##0.000", "total": "sum" },
                    { "label": "Closed Area", "key": "closed_area", "num_format": "#,##0.000", "total": "sum" },
                    { "label": "Area Certainty", "key": "area_certainty" },
                    { "label": "Entity Types", "key": "types" },
                ],
                "rows": layer_rows,
            },
            {
                "name": "Blocks",
                "title": "Block Counts",
                "subtitle": subtitle,
                "auto_filter": true,
                "headers": [
                    { "label": "Block", "key": "block", "total": "Total" },
                    { "label": "Count", "key": "count", "num_format": "#,##0", "total": "sum" },
                    { "label": "Dynamic Count", "key": "dynamic_count", "num_format": "#,##0", "total": "sum" },
                    { "label": "Layers", "key": "layers" },
                    { "label": "Sample Attributes", "key": "sample_attribs" },
                ],
                "rows": block_rows,
            },
        ]
    });
    export_xlsx_spec(out_path, &spec, |raw| {
        Err(CadError::invalid_args(format!(
            "measure --xlsx does not accept image path '{raw}'"
        )))
    })
    .map(|_| ())
}

fn build_measure_summary_rows(
    stats: &StatsOutput,
    area_certainty: &str,
    entities_formula: Option<&str>,
    inserts_formula: Option<&str>,
    length_formula: Option<&str>,
) -> Vec<Value> {
    let diag_status = if stats.degraded || stats.loops_incomplete {
        "warning"
    } else {
        "ok"
    };
    let area_status = if stats.degraded || stats.loops_incomplete || area_certainty != "exact" {
        "pending"
    } else {
        "ok"
    };
    let metric_cell = |formula: Option<&str>, val: Option<f64>| -> Value {
        match (formula, val) {
            (Some(f), Some(v)) => json!({ "f": f, "v": v }),
            (Some(f), None) => json!({ "f": f }),
            (None, Some(v)) => json!(v),
            (None, None) => Value::Null,
        }
    };
    vec![
        json!({
            "metric": "Total Visible Entities",
            "value": {
                "f": entities_formula.unwrap_or("=0"),
                "v": stats.total_visible_entities,
                "num_format": "#,##0"
            },
            "unit": "entities",
            "status": "ok",
            "notes": format!("Layout selection: {}", stats.layout_selection_reason),
        }),
        json!({
            "metric": "Total Block Inserts",
            "value": {
                "f": inserts_formula.unwrap_or("=0"),
                "v": stats.total_inserts,
                "num_format": "#,##0"
            },
            "unit": "inserts",
            "status": "ok",
            "notes": format!("Unique blocks: {}", stats.by_block.len()),
        }),
        json!({
            "metric": "Total Linear Length",
            "value": metric_cell(length_formula, Some(stats.total_linear_length)),
            "unit": stats.units.name,
            "status": diag_status,
            "notes": stats.measure_unit.as_deref().unwrap_or("drawing units"),
        }),
        json!({
            "metric": "Hatch Area",
            "value": stats.hatch_area,
            "unit": format!("{}^2", stats.units.name),
            "status": "ok",
            "notes": "Sum of decoded HATCH areas",
        }),
        json!({
            "metric": "Total Gross Area",
            "value": stats.total_gross_area,
            "unit": format!("{}^2", stats.units.name),
            "status": area_status,
            "notes": format!("Area certainty: {area_certainty}"),
        }),
        json!({
            "metric": "Total Net Area",
            "value": stats.total_net_area,
            "unit": format!("{}^2", stats.units.name),
            "status": area_status,
            "notes": format!("Degraded={}, IncompleteLoops={}", stats.degraded, stats.loops_incomplete),
        }),
        json!({
            "metric": "Total Net Area (m2)",
            "value": stats.total_net_area_m2,
            "unit": "m2",
            "status": if stats.total_net_area_m2.is_some() { area_status } else { "unverified" },
            "notes": stats.area_m2_unavailable_reason.as_deref().unwrap_or(&stats.scale_source),
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use calamine::{open_workbook, Data, Reader, Xlsx};
    use tempfile::tempdir;
    use zip::ZipArchive;

    fn read_zip_entry(path: &Path, member: &str) -> String {
        let f = File::open(path).unwrap();
        let mut archive = ZipArchive::new(f).unwrap();
        let mut entry = archive.by_name(member).unwrap();
        let mut s = String::new();
        entry.read_to_string(&mut s).unwrap();
        s
    }

    #[test]
    fn symbolic_formula_expansion_preserves_quotes_and_rejects_unknown() {
        let lookup = BTreeMap::from([
            ("长度".to_owned(), 1u16),
            ("净高".to_owned(), 2u16),
            ("扣洞".to_owned(), 3u16),
            ("A".to_owned(), 0u16),
        ]);
        let expanded = expand_symbolic_formula(
            "=({长度} * {净高} - {扣洞}) + IF('Sheet{长度}'!A1>0, \"{净高}\", 0)",
            &lookup,
            4,
        )
        .unwrap();
        assert_eq!(
            expanded,
            "(B4 * C4 - D4) + IF('Sheet{长度}'!A1>0, \"{净高}\", 0)"
        );

        let err = expand_symbolic_formula("={MissingCol}*2", &lookup, 2).unwrap_err();
        assert!(err.message().contains("MissingCol"));
    }

    #[test]
    fn export_xlsx_writes_live_formulas_totals_cross_sheet_refs_and_highlights() {
        let tmp = tempdir().unwrap();
        let out = tmp.path().join("qto.xlsx");
        let spec = json!({
            "sheets": [
                {
                    "name": "Summary",
                    "title": "Project Summary",
                    "headers": ["Category", "Area_m2", "Cost"],
                    "rows": [
                        ["Walls", { "f": "=Detail!F5", "v": 27.0 }, { "f": "={Area_m2}*85", "v": 2295.0 }],
                        ["Review", 0.0, 0.0]
                    ],
                    "summary_rows": [
                        ["Grand Total", "=SUM(B3:B4)", "=SUM(C3:C4)"]
                    ]
                },
                {
                    "name": "Detail:Zone/1",
                    "headers": [
                        { "label": "Zone", "key": "zone", "total": "合计" },
                        { "label": "Length_m", "key": "len", "num_format": "0.00" },
                        { "label": "Height_m", "key": "h", "num_format": "0.00" },
                        { "label": "Opening_m2", "key": "ded", "num_format": "0.00", "total": "sum" },
                        { "label": "Net_m2", "key": "net", "row_formula": "{len} * {h} - {ded}", "total": "sum", "num_format": "0.00" },
                        { "label": "Status", "key": "status" }
                    ],
                    "rows": [
                        { "zone": "W-1", "len": 5.0, "h": 3.0, "ded": 1.5, "status": "ok" },
                        { "zone": "W-2", "len": 4.5, "h": 3.0, "ded": 0.0, "status": "待核实" }
                    ],
                    "summary_rows": [
                        ["Check", null, null, null, "=SUM(E2:E3)", { "f": "=E4" }]
                    ]
                }
            ]
        });

        let receipt = export_xlsx_spec(&out, &spec, |_| {
            Err(CadError::invalid_args("no images expected"))
        })
        .unwrap();
        assert_eq!(receipt["ok"], json!(true));
        assert_eq!(receipt["sheet_count"], json!(2));
        assert_eq!(receipt["sheets"][1]["name"], json!("Detail_Zone_1"));
        assert_eq!(receipt["sheets"][1]["highlighted_rows"], json!(1));
        assert_eq!(receipt["sheets"][1]["formula_cells"], json!(6));

        let mut wb: Xlsx<_> = open_workbook(&out).unwrap();
        let names = wb.sheet_names();
        assert_eq!(names, vec!["Summary".to_owned(), "Detail_Zone_1".to_owned()]);

        let summary_range = wb.worksheet_range("Summary").unwrap();
        assert_eq!(summary_range.get((2, 1)), Some(&Data::Float(27.0)));
        assert_eq!(summary_range.get((2, 2)), Some(&Data::Float(2295.0)));

        let sheet1_xml = read_zip_entry(&out, "xl/worksheets/sheet1.xml");
        assert!(sheet1_xml.contains("<f>Detail!F5</f>"), "xml={sheet1_xml}");
        assert!(sheet1_xml.contains("<f>B3*85</f>"), "xml={sheet1_xml}");
        assert!(sheet1_xml.contains("<f>SUM(C3:C4)</f>"), "xml={sheet1_xml}");

        let sheet2_xml = read_zip_entry(&out, "xl/worksheets/sheet2.xml");
        assert!(sheet2_xml.contains("<f>B2 * C2 - D2</f>"), "xml={sheet2_xml}");
        assert!(sheet2_xml.contains("<f>B3 * C3 - D3</f>"), "xml={sheet2_xml}");
        assert!(sheet2_xml.contains("<f>SUM(E2:E3)</f>"), "xml={sheet2_xml}");

        let styles_xml = read_zip_entry(&out, "xl/styles.xml");
        assert!(styles_xml.contains("FFF9C4"), "expected yellow highlight fill in styles.xml");
    }

    #[test]
    fn empty_data_rows_do_not_emit_inverted_sum_range() {
        let tmp = tempdir().unwrap();
        let out = tmp.path().join("empty.xlsx");
        let spec = json!({
            "sheets": [{
                "name": "Empty",
                "headers": [
                    { "label": "Item", "total": "Total" },
                    { "label": "Area", "total": "sum" }
                ],
                "rows": []
            }]
        });
        export_xlsx_spec(&out, &spec, |_| unreachable!()).unwrap();
        let sheet_xml = read_zip_entry(&out, "xl/worksheets/sheet1.xml");
        assert!(!sheet_xml.contains("SUM("));
    }

    #[test]
    fn embeds_bounded_png_image_into_workbook_media() {
        let tmp = tempdir().unwrap();
        let img_path = tmp.path().join("tiny.png");
        // Valid 1x1 RGB PNG generated cleanly via `image` crate already in dependencies.
        let img_buf = image::RgbImage::from_pixel(2, 2, image::Rgb([10, 20, 30]));
        img_buf.save(&img_path).unwrap();

        let out = tmp.path().join("with_img.xlsx");
        let spec = json!({
            "sheets": [{
                "name": "Visual",
                "headers": ["Label"],
                "rows": [["Evidence"]],
                "images": [{ "path": "tiny.png", "row": 3, "col": 0, "scale_width": 0.5, "scale_height": 0.5 }]
            }]
        });
        let receipt = export_xlsx_spec(&out, &spec, |raw| {
            if raw == "tiny.png" {
                Ok(img_path.clone())
            } else {
                Err(CadError::invalid_args("unexpected path"))
            }
        })
        .unwrap();
        assert_eq!(receipt["sheets"][0]["images_embedded"], json!(1));
        let f = File::open(&out).unwrap();
        let archive = ZipArchive::new(f).unwrap();
        assert!(archive
            .file_names()
            .any(|n| n.is_ok_and(|name| name.starts_with("xl/media/image"))));
    }
}
