#![allow(unused_imports)]
use acadrust::entities::{AttachmentPoint, Entity, TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, Color, DwgReader, DxfReader, EntityType, Handle};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use crate::{
    advanced_tables, batch_frames, cad_protocol, cad_trace, ctb, curves, decode_ctx, domains,
    expander, fidelity_ext, format_units, hatch_table, health_annotate, mcp_stdio, pdf_export,
    protocol, render, rich_ir, scene_ir, shx_font, svg_labels, symbol_match, tiles, topology,
    transform, v7_bridge,
};

use crate::{
    build_layer_states, check_block_expand, detect_declared_unit_vote_from_texts,
    ensure_domain_hooks_registered, parse_dimpost_unit_to_m, BlockExpandGuard, DeclaredUnitVote,
    LayerState, BUILD_GIT_HEAD, BUILD_ID, BUILD_SRC_HASH, CORE_VERSION, MAX_BLOCK_DEPTH,
};
use crate::doc_loader::*;
use crate::geometry_core::*;
use crate::dimensions_scale::*;
use crate::inspect_engine::*;
use crate::titleblock_tables::*;
use crate::measure_search::*;

/// Unified MINSERT row/column expansion cap across all extraction, Scene-IR & render pipelines.
pub const MAX_MINSERT_GRID: usize = 200;

/// Normalized scale & unit context computed for a drawing sheet so thresholds scale cleanly
/// from meter/inch layouts to millimeter detail sheets without hardcoded world-unit constants.
#[derive(Debug, Clone, Copy)]
pub struct DrawingScaleContext {
    pub sheet_w: f64,
    pub sheet_h: f64,
    pub sheet_diag: f64,
    pub median_text_h: f64,
    pub insunits_code: i16,
    pub insunits_to_mm: Option<f64>,
}

impl DrawingScaleContext {
    /// Conversion factor from `$INSUNITS` code to millimeters (`None` for unitless/unknown).
    pub fn insunits_scale_to_mm(code: i16) -> Option<f64> {
        match code {
            1 => Some(25.4),           // Inches
            2 => Some(304.8),          // Feet
            3 => Some(1_609_344.0),    // Miles
            4 => Some(1.0),            // Millimeters
            5 => Some(10.0),           // Centimeters
            6 => Some(1000.0),         // Meters
            7 => Some(1_000_000.0),    // Kilometers
            8 => Some(0.0000254),      // Microinches
            9 => Some(0.0254),         // Mils
            10 => Some(914.4),         // Yards
            14 => Some(100.0),         // Decimeters
            _ => None,
        }
    }

    pub fn from_span_and_texts(
        doc: &CadDocument,
        span_w: f64,
        span_h: f64,
        text_heights: &[f64],
    ) -> Self {
        let w = span_w.abs().max(1e-6);
        let h = span_h.abs().max(1e-6);
        let diag = w.hypot(h).max(1e-6);
        let insunits_code = doc.header.insertion_units;
        let insunits_to_mm = Self::insunits_scale_to_mm(insunits_code);
        let mut hs: Vec<f64> = text_heights
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 1e-6 && *v < 1e7)
            .collect();
        let median_text_h = if !hs.is_empty() {
            hs.sort_by(|a, b| a.total_cmp(b));
            hs[hs.len() / 2]
        } else if diag.is_finite() && diag > 1e-5 {
            (diag * 0.004).max(1e-4)
        } else {
            insunits_to_mm.map(|s| 3.5 / s).unwrap_or(2.5)
        };
        Self {
            sheet_w: w,
            sheet_h: h,
            sheet_diag: diag,
            median_text_h,
            insunits_code,
            insunits_to_mm,
        }
    }

    pub fn from_doc_and_ents(
        doc: &CadDocument,
        ents: &[&EntityType],
        layer_states: &HashMap<String, LayerState>,
        blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    ) -> Self {
        let mut boxes: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(ents.len().min(4096));
        let mut text_hs: Vec<f64> = Vec::with_capacity(256);
        let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 2);
        fn collect_hs(
            doc: &CadDocument,
            e: &EntityType,
            layer_states: &HashMap<String, LayerState>,
            scale_est: f64,
            depth: usize,
            stack: &mut Vec<String>,
            out: &mut Vec<f64>,
        ) {
            if depth > MAX_BLOCK_DEPTH || out.len() >= 2048 || !entity_is_visible(e, layer_states) {
                return;
            }
            match e {
                EntityType::Text(t) if t.height.is_finite() && t.height.abs() > 1e-6 => {
                    out.push(t.height.abs() * scale_est);
                }
                EntityType::MText(m) if m.height.is_finite() && m.height.abs() > 1e-6 => {
                    out.push(m.height.abs() * scale_est);
                }
                EntityType::AttributeEntity(a) if a.height.is_finite() && a.height.abs() > 1e-6 => {
                    out.push(a.height.abs() * scale_est);
                }
                other if cad_kernel::is_insert(other) => {
                    let ins = cad_kernel::as_insert(other).unwrap();
                    for att in &ins.attributes {
                        if !att.flags.invisible && att.height.is_finite() && att.height.abs() > 1e-6 {
                            out.push(att.height.abs() * scale_est);
                        }
                    }
                    if check_block_expand(depth, &ins.block_name, stack) == BlockExpandGuard::Allow {
                        if let Some(br) = cad_kernel::resolve_insert_block(doc, ins) {
                            let child_s = scale_est
                                * ((ins.x_scale().abs() + ins.y_scale().abs()) * 0.5).max(1e-6);
                            stack.push(ins.block_name.clone());
                            for &h in &br.entity_handles {
                                if out.len() >= 2048 {
                                    break;
                                }
                                if let Some(be) = doc.get_entity(h) {
                                    collect_hs(doc, be, layer_states, child_s, depth + 1, stack, out);
                                }
                            }
                            stack.pop();
                        }
                    }
                }
                _ => {}
            }
        }
        for &e in ents {
            if !entity_is_visible(e, layer_states) {
                continue;
            }
            if let Some(bb) = entity_bbox_rotated_indexed(doc, e, blk_bboxes, None, 1.0, 0.0, false) {
                boxes.push(bb);
            }
            if text_hs.len() < 2048 {
                collect_hs(doc, e, layer_states, 1.0, 0, &mut stack, &mut text_hs);
            }
        }
        let (sw, sh) = compute_smart_bbox_rs(&boxes)
            .map(|b| ((b.xmax - b.xmin).abs(), (b.ymax - b.ymin).abs()))
            .unwrap_or((100.0, 100.0));
        Self::from_span_and_texts(doc, sw, sh, &text_hs)
    }

    pub fn leader_text_max_dist(&self) -> f64 {
        (self.median_text_h * 8.0)
            .max(self.sheet_diag * 0.03)
            .max(1e-3)
    }

    pub fn leader_geom_max_dist(&self) -> f64 {
        (self.median_text_h * 25.0)
            .max(self.sheet_diag * 0.08)
            .max(1e-3)
    }

    pub fn default_diff_tol(&self) -> f64 {
        (self.sheet_diag * 0.002)
            .max(self.median_text_h * 0.5)
            .max(1e-4)
    }

    pub fn default_gap_tol(&self) -> f64 {
        (self.sheet_diag * 2e-4)
            .clamp(1e-4, (self.median_text_h * 0.25).max(1e-4))
    }

    pub fn min_area_eps(&self) -> f64 {
        (self.sheet_diag * 1e-4).powi(2).max(1e-10)
    }

    pub fn text_search_radius(&self) -> f64 {
        (self.median_text_h * 20.0)
            .max(self.sheet_diag * 0.06)
            .max(1e-3)
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
extern "C" {
    fn malloc_trim(pad: usize) -> i32;
}

static CUSTOM_HEAP_COLLECTOR: OnceLock<fn()> = OnceLock::new();

/// Register a process-level allocator purge callback (e.g. `mi_collect(true)` in the
/// standalone CLI/MCP binary which installs `mimalloc` as `#[global_allocator]`).
pub fn register_heap_collector(f: fn()) {
    let _ = CUSTOM_HEAP_COLLECTOR.set(f);
}

pub fn maybe_trim_heap(entities: usize) {
    if entities <= 50_000 {
        return;
    }
    // If the binary installed mimalloc, trigger `mi_collect(true)` to return unused OS pages.
    if let Some(collect) = CUSTOM_HEAP_COLLECTOR.get() {
        collect();
        return;
    }
    // Fallback for glibc-backed builds (e.g. PyO3 cdylib on Linux GNU).
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        malloc_trim(0);
    }
}

// ---------------------------------------------------------------------------
// Text decoding (CAD %%c/%%d/%%p, \U+XXXX, MTEXT formatting strip)
// ---------------------------------------------------------------------------
pub(crate) fn cad_text_has_underline(raw: &str) -> bool {
    if raw.is_empty() {
        return false;
    }
    raw.contains("%%u")
        || raw.contains("%%U")
        || raw.contains("\\L")
}

pub(crate) fn format_cad_num(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{:.4}", v);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

pub(crate) fn resolve_field_object_text(doc: &CadDocument, h: Handle, depth: usize) -> String {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    resolve_field_object_text_with_ctx(doc, &decode_ctx, h, depth)
}

pub(crate) fn resolve_field_object_text_with_ctx(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    h: Handle,
    depth: usize,
) -> String {
    let mut visited = std::collections::HashSet::new();
    resolve_field_object_text_with_ctx_rec(doc, decode_ctx, h, depth, &mut visited)
}

fn resolve_field_object_text_with_ctx_rec(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    h: Handle,
    depth: usize,
    visited: &mut std::collections::HashSet<Handle>,
) -> String {
    if depth > MAX_BLOCK_DEPTH || h.is_null() || !visited.insert(h) {
        return String::new();
    }
    let res = match doc.objects.get(&h) {
        Some(ObjectType::Field(f)) => {
            let s = decode_ctx.strip_mtext(&f.value_string, "");
            if !s.is_empty() {
                s
            } else {
                let d = decode_ctx.strip_mtext(f.value.display(), "");
                if !d.is_empty() {
                    d
                } else if matches!(
                    f.value.value_type,
                    acadrust::entities::CellValueType::Long
                        | acadrust::entities::CellValueType::Double
                ) && f.value.numeric_value.is_finite()
                {
                    format_cad_num(f.value.numeric_value)
                } else {
                    let mut parts = Vec::new();
                    for &ch in &f.child_fields {
                        let cs = resolve_field_object_text_with_ctx_rec(
                            doc,
                            decode_ctx,
                            ch,
                            depth + 1,
                            visited,
                        );
                        if !cs.is_empty() {
                            parts.push(cs);
                        }
                    }
                    parts.join("")
                }
            }
        }
        Some(ObjectType::FieldList(fl)) => {
            let mut parts = Vec::new();
            for &ch in &fl.fields {
                let cs = resolve_field_object_text_with_ctx_rec(
                    doc,
                    decode_ctx,
                    ch,
                    depth + 1,
                    visited,
                );
                if !cs.is_empty() {
                    parts.push(cs);
                }
            }
            parts.join(" ")
        }
        _ => String::new(),
    };
    visited.remove(&h);
    res
}

/// Resolve an `INSERT`'s effective block definition name, recovering the parent
/// dynamic block name for anonymous `*U...` instances via `AcDbBlockRepBTag` /
/// `dynamic_definition_for_insert` / `dynamic_block_definition`.
pub(crate) fn resolve_effective_block_name_rs(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
) -> (String, bool) {
    let find_name_by_handle = |h: Handle| -> Option<String> {
        doc.block_records
            .iter()
            .find(|br| br.handle == h)
            .map(|br| br.name.clone())
            .filter(|n| !n.trim().is_empty())
    };
    if let Some(def_h) = doc.dynamic_definition_for_insert(ins.common.handle) {
        if let Some(name) = find_name_by_handle(def_h) {
            return (name, true);
        }
    }
    if let Some(br) = cad_kernel::resolve_insert_block(doc, ins) {
        if let Some(def_h) = doc.dynamic_block_definition(br.handle) {
            if let Some(name) = find_name_by_handle(def_h) {
                return (name, true);
            }
        }
        if doc.is_dynamic_block(br.handle)
            || (br.is_anonymous() && ins.block_name.starts_with("*U"))
        {
            return (ins.block_name.clone(), true);
        }
    }
    let is_anon_dyn = ins.block_name.starts_with("*U");
    (ins.block_name.clone(), is_anon_dyn)
}

pub(crate) fn iter_object_entries_deterministic<'a>(
    doc: &'a CadDocument,
) -> Vec<(acadrust::Handle, &'a ObjectType)> {
    let mut pairs: Vec<(acadrust::Handle, &'a ObjectType)> =
        doc.objects.iter().map(|(&h, obj)| (h, obj)).collect();
    pairs.sort_unstable_by_key(|(h, _)| h.value());
    pairs
}

/// Iterate all `doc.objects` in deterministic ascending `Handle` order,
/// avoiding randomized `HashMap` (`RandomState`) iteration order across runs.
pub(crate) fn iter_objects_deterministic<'a>(doc: &'a CadDocument) -> Vec<&'a ObjectType> {
    iter_object_entries_deterministic(doc)
        .into_iter()
        .map(|(_, obj)| obj)
        .collect()
}

/// Extract structured `ACAD_FIELD` formula/reference records from `doc.objects`.
pub(crate) fn collect_dynamic_fields_rs(doc: &CadDocument) -> Vec<DynamicFieldItem> {
    const MAX_FIELDS: usize = 4096;
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let mut out = Vec::new();
    for obj in iter_objects_deterministic(doc) {
        let ObjectType::Field(f) = obj else {
            continue;
        };
        let value = resolve_field_object_text_with_ctx(doc, &decode_ctx, f.handle, 0);
        let code = f.code.trim().to_string();
        if value.is_empty() && code.is_empty() {
            continue;
        }
        let owner_handle = (!f.owner.is_null()).then(|| format!("{:X}", f.owner.value()));
        let referenced_handles: Vec<String> = f
            .referenced_objects
            .iter()
            .filter(|h| !h.is_null())
            .map(|h| format!("{:X}", h.value()))
            .collect();
        out.push(DynamicFieldItem {
            handle: format!("{:X}", f.handle.value()),
            owner_handle,
            evaluator_id: f.evaluator_id.clone(),
            code,
            format: f.format.clone(),
            value,
            referenced_handles,
        });
    }
    out.sort_by(|a, b| a.handle.cmp(&b.handle));
    out.truncate(MAX_FIELDS);
    out
}

pub(crate) fn resolve_table_cell_text(
    doc: &CadDocument,
    cell: &acadrust::entities::TableCell,
) -> String {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    resolve_table_cell_text_with_ctx(doc, &decode_ctx, cell)
}

pub(crate) fn resolve_table_cell_text_with_ctx(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    cell: &acadrust::entities::TableCell,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    for content in &cell.contents {
        let mut piece = decode_ctx.strip_mtext(content.value.display(), "");
        if piece.is_empty() {
            if let Some(fh) = content.field_handle {
                piece = resolve_field_object_text_with_ctx(doc, decode_ctx, fh, 0);
            }
        }
        if piece.is_empty()
            && matches!(
                content.value.value_type,
                acadrust::entities::CellValueType::Long | acadrust::entities::CellValueType::Double
            )
            && content.value.numeric_value.is_finite()
        {
            piece = format_cad_num(content.value.numeric_value);
        }
        if !piece.is_empty() {
            parts.push(piece);
        }
    }
    if parts.is_empty() {
        if let Some(vh) = cell.value_handle {
            let s = resolve_field_object_text(doc, vh, 0);
            if !s.is_empty() {
                parts.push(s);
            }
        }
    }
    parts.join(" ").replace('\n', " ").trim().to_string()
}

pub(crate) enum DwgPercentCodePage {
    SingleByte(&'static encoding_rs::Encoding),
    MultiByte,
}

pub(crate) fn resolve_dwg_percent_code_page(code_page: &str) -> DwgPercentCodePage {
    let trimmed = code_page.trim();
    if trimmed.is_empty() {
        return DwgPercentCodePage::SingleByte(encoding_rs::WINDOWS_1252);
    }
    // Delegate DXF `$DWGCODEPAGE` resolution to `acadrust::io::dxf::code_page`, then fall back to
    // WHATWG `encoding_rs::Encoding::for_label` for aliases like `CP936`/`GBK`/`Shift_JIS`/`CP1250`.
    if let Some(legacy) = acadrust::io::dxf::code_page::try_encoding_from_code_page(trimmed) {
        return match legacy {
            acadrust::io::dxf::code_page::LegacyEncoding::Whatwg(e)
            | acadrust::io::dxf::code_page::LegacyEncoding::WhatwgExact(e) => {
                if e.is_single_byte() {
                    DwgPercentCodePage::SingleByte(e)
                } else {
                    DwgPercentCodePage::MultiByte
                }
            }
            acadrust::io::dxf::code_page::LegacyEncoding::Johab => DwgPercentCodePage::MultiByte,
            acadrust::io::dxf::code_page::LegacyEncoding::Oem(_) => {
                DwgPercentCodePage::SingleByte(encoding_rs::WINDOWS_1252)
            }
        };
    }
    if trimmed.eq_ignore_ascii_case("dos936") || trimmed.eq_ignore_ascii_case("ks_c_5601") {
        return DwgPercentCodePage::MultiByte;
    }
    let normalized = trimmed.replace('_', "-");
    if let Some(enc) = encoding_rs::Encoding::for_label(normalized.as_bytes())
        .or_else(|| encoding_rs::Encoding::for_label(trimmed.as_bytes()))
    {
        if std::ptr::eq(enc, encoding_rs::UTF_8) {
            return DwgPercentCodePage::SingleByte(encoding_rs::WINDOWS_1252);
        }
        return if enc.is_single_byte() {
            DwgPercentCodePage::SingleByte(enc)
        } else {
            DwgPercentCodePage::MultiByte
        };
    }
    // AutoCAD default Western code page (ANSI_1252 / empty / ISO8859-1 / UTF-8)
    DwgPercentCodePage::SingleByte(encoding_rs::WINDOWS_1252)
}

/// Standard AutoCAD DXF `%%nnn` decimal codepoint decoder (1–3 digits) honoring `$DWGCODEPAGE`.
///
/// - Bytes `32..=127` decode as printable ASCII.
/// - Bytes `128..=255` decode through the active `$DWGCODEPAGE` via `encoding_rs` (defaulting to
///   `windows-1252`, so `%%131 -> 'ƒ'`, `%%132 -> '„'`, `%%233 -> 'é'`).
/// - Under multi-byte code pages (`ANSI_936`, `ANSI_932`, `ANSI_949`, `ANSI_950`), a single byte
///   `>= 0x80` cannot be decoded independently: the literal `%%nnn` token is preserved and
///   `undecodable_percent_code` is counted.
/// - Undefined single-byte slots or C1 control code points (`U+0080..=U+009F`) are NEVER emitted;
///   they preserve literal `%%nnn` and increment `undecodable_percent_code`.
pub(crate) fn decode_dxf_percent_codepoints_cp(s: &str, code_page: &str) -> (String, usize) {
    if !s.contains("%%") {
        return (s.to_string(), 0);
    }
    let cp_kind = resolve_dwg_percent_code_page(code_page);
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len());
    let mut undecodable = 0usize;
    let mut i = 0usize;
    while i < n {
        if chars[i] == '%' && i + 1 < n && chars[i + 1] == '%' {
            if i + 2 < n && chars[i + 2] == '%' {
                // %%% or %%%% -> literal '%'
                if i + 3 < n && chars[i + 3] == '%' {
                    out.push('%');
                    i += 4;
                } else {
                    out.push('%');
                    i += 3;
                }
                continue;
            }
            if i + 2 < n {
                match chars[i + 2] {
                    'c' | 'C' => {
                        out.push('Ø');
                        i += 3;
                        continue;
                    }
                    'd' | 'D' => {
                        out.push('°');
                        i += 3;
                        continue;
                    }
                    'p' | 'P' => {
                        out.push('±');
                        i += 3;
                        continue;
                    }
                    'u' | 'U' | 'o' | 'O' | 'k' | 'K' => {
                        i += 3;
                        continue;
                    }
                    d if d.is_ascii_digit() => {
                        let start = i + 2;
                        let mut end = start;
                        while end < n && end - start < 3 && chars[end].is_ascii_digit() {
                            end += 1;
                        }
                        let digits: String = chars[start..end].iter().collect();
                        if let Ok(cp) = digits.parse::<u32>() {
                            if (32..=127).contains(&cp) {
                                out.push(cp as u8 as char);
                                i = end;
                                continue;
                            } else if (128..=255).contains(&cp) {
                                match cp_kind {
                                    DwgPercentCodePage::MultiByte => {
                                        // Single byte >= 0x80 cannot be independently decoded in DBCS
                                        undecodable += 1;
                                        for &ch in &chars[i..end] {
                                            out.push(ch);
                                        }
                                        i = end;
                                        continue;
                                    }
                                    DwgPercentCodePage::SingleByte(enc) => {
                                        let byte = [cp as u8];
                                        let (decoded, had_err) =
                                            enc.decode_without_bom_handling(&byte);
                                        let mut dec_chars = decoded.chars();
                                        let valid_ch = match (dec_chars.next(), dec_chars.next()) {
                                            (Some(ch), None)
                                                if !had_err
                                                    && ch != '\u{FFFD}'
                                                    && !('\u{0080}'..='\u{009F}').contains(&ch) =>
                                            {
                                                Some(ch)
                                            }
                                            _ => None,
                                        };
                                        if let Some(ch) = valid_ch {
                                            out.push(ch);
                                            i = end;
                                            continue;
                                        } else {
                                            undecodable += 1;
                                            for &ch in &chars[i..end] {
                                                out.push(ch);
                                            }
                                            i = end;
                                            continue;
                                        }
                                    }
                                }
                            } else if cp > 255 {
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                    i = end;
                                    continue;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    (out, undecodable)
}

/// Strip C0 control chars (except `\n`, `\r`, `\t`), DEL (`0x7F`), and ALL C1 control chars
/// (`U+0080..=U+009F`) so no text API ever emits unprintable control codes.
#[inline]
pub(crate) fn strip_control_chars_c0_c1(s: String) -> String {
    if !s.chars().any(|c| {
        let u = c as u32;
        u == 0x7f
            || (u < 0x20 && !matches!(c, '\n' | '\r' | '\t'))
            || (0x80..=0x9f).contains(&u)
    }) {
        return s;
    }
    s.chars()
        .filter(|&c| {
            let u = c as u32;
            u != 0x7f
                && (u >= 0x20 || matches!(c, '\n' | '\r' | '\t'))
                && !(0x80..=0x9f).contains(&u)
        })
        .collect()
}

/// Full font- and code-page-aware CAD text decoder returning `(decoded, undecodable_percent_codes, rebar_inferred_by_name)`.
pub fn decode_cad_text_with_font_cp_rs(
    raw: &str,
    font_name: &str,
    code_page: &str,
) -> (String, usize, bool) {
    let legacy_enc = acadrust::io::dxf::code_page::encoding_from_code_page(code_page)
        .unwrap_or_else(|| acadrust::io::dxf::code_page::LegacyEncoding::from(encoding_rs::WINDOWS_1252));
    let reg = crate::shx_font::ShxFontRegistry::global_snapshot();
    crate::decode_ctx::decode_cad_text_with_registry(
        raw,
        font_name,
        code_page,
        legacy_enc,
        Some(&reg),
    )
}

pub fn decode_cad_text_with_font_rs(raw: &str, font_name: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    crate::decode_ctx::DocDecodeCtx::default_western().decode_text(raw, font_name)
}

pub fn decode_cad_text_rs(raw: &str) -> String {
    decode_cad_text_with_font_rs(raw, "")
}

pub(crate) fn format_dim_override_text(ov: &str, meas: f64) -> String {
    let val_str = if meas.is_finite() {
        let r = (meas * 1000.0).round() / 1000.0;
        if (r - r.round()).abs() < 1e-6 && r.abs() < 1e15 {
            format!("{}", r.round() as i64)
        } else {
            format_cad_num(r)
        }
    } else {
        String::new()
    };
    if ov.is_empty() {
        val_str
    } else if ov.contains("<>") {
        if val_str.is_empty() && ov == "<>" {
            String::new()
        } else {
            ov.replace("<>", &val_str)
        }
    } else {
        ov.to_string()
    }
}

pub(crate) fn text_anchor_ocs(t: &acadrust::entities::Text) -> (f64, f64) {
    let use_ap = match t.horizontal_alignment {
        TextHorizontalAlignment::Center
        | TextHorizontalAlignment::Middle
        | TextHorizontalAlignment::Right => true,
        TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => false,
        _ => matches!(
            t.vertical_alignment,
            TextVerticalAlignment::Top | TextVerticalAlignment::Middle
        ),
    };
    let pt = if use_ap {
        if let Some(ap) = t.alignment_point {
            if ap.x.abs() > 1e-6
                || ap.y.abs() > 1e-6
                || (t.insertion_point.x.abs() <= 1e-6 && t.insertion_point.y.abs() <= 1e-6)
            {
                ap
            } else {
                t.insertion_point
            }
        } else {
            t.insertion_point
        }
    } else {
        t.insertion_point
    };
    ocs_xy(t.normal.z, pt.x, pt.y)
}

pub(crate) fn map_unicode_superscript(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(s.len() * 2);
    for ch in s.chars() {
        let mapped = match ch {
            '0' => '⁰',
            '1' => '¹',
            '2' => '²',
            '3' => '³',
            '4' => '⁴',
            '5' => '⁵',
            '6' => '⁶',
            '7' => '⁷',
            '8' => '⁸',
            '9' => '⁹',
            '+' => '⁺',
            '-' => '⁻',
            '=' => '⁼',
            '(' => '⁽',
            ')' => '⁾',
            'n' => 'ⁿ',
            'i' => 'ⁱ',
            _ => return None,
        };
        out.push(mapped);
    }
    Some(out)
}

pub(crate) fn map_unicode_subscript(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(s.len() * 2);
    for ch in s.chars() {
        let mapped = match ch {
            '0' => '₀',
            '1' => '₁',
            '2' => '₂',
            '3' => '₃',
            '4' => '₄',
            '5' => '₅',
            '6' => '₆',
            '7' => '₇',
            '8' => '₈',
            '9' => '₉',
            '+' => '₊',
            '-' => '₋',
            '=' => '₌',
            '(' => '₍',
            ')' => '₎',
            _ => return None,
        };
        out.push(mapped);
    }
    Some(out)
}

/// Build lowercase TextStyle name -> (width_factor, fixed_height) lookup table.
pub(crate) fn build_text_style_map(doc: &CadDocument) -> HashMap<String, (f64, f64)> {
    let mut map = HashMap::with_capacity(doc.text_styles.len());
    for st in doc.text_styles.iter() {
        let wf = if st.width_factor.is_finite() && st.width_factor > 0.1 {
            st.width_factor
        } else {
            1.0
        };
        let fh = if st.height.is_finite() && st.height > 0.0 {
            st.height
        } else {
            0.0
        };
        map.insert(st.name.to_ascii_lowercase(), (wf, fh));
    }
    map
}

/// Resolve effective (width_factor, height) inheriting from TextStyle when entity uses default/zero.
pub(crate) fn resolve_style_wf_h(
    styles: &HashMap<String, (f64, f64)>,
    style_name: &str,
    ent_wf: Option<f64>,
    ent_h: f64,
    default_wf: f64,
) -> (f64, f64) {
    let (st_wf, st_h) = styles
        .get(&style_name.to_ascii_lowercase())
        .copied()
        .unwrap_or((1.0, 0.0));
    let h = if ent_h.is_finite() && ent_h.abs() > 1e-6 {
        ent_h.abs()
    } else if st_h > 1e-6 {
        st_h
    } else {
        2.5
    };
    let wf = match ent_wf {
        Some(w) if w.is_finite() && w > 0.1 => {
            if (w - 1.0).abs() < 1e-3 && (st_wf - 1.0).abs() >= 1e-3 {
                st_wf
            } else if (w - 1.0).abs() < 1e-3 {
                default_wf
            } else {
                w
            }
        }
        _ => {
            if (st_wf - 1.0).abs() >= 1e-3 {
                st_wf
            } else {
                default_wf
            }
        }
    };
    (wf.clamp(0.30, 2.0), h)
}

/// Parse leading (pre-visible-text) MTEXT `\H` and `\W` overrides (supporting both absolute and `x` multipliers),
/// ignoring mid-string scoped superscripts like `m\H0.7x;\S3^ ;`.
pub(crate) fn parse_mtext_leading_hw(raw: &str, base_h: f64, base_wf: f64) -> (f64, f64) {
    let mut h_eff = base_h;
    let mut wf = base_wf;
    let mut got_h = false;
    let mut got_w = false;
    let bytes = raw.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let b = bytes[idx];
        if b == b'{' || b == b'}' || b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
            idx += 1;
            continue;
        }
        if b == b'\\' && idx + 1 < bytes.len() {
            let code = bytes[idx + 1];
            match code {
                b'L' | b'l' | b'O' | b'o' | b'K' | b'k' | b'P' => {
                    idx += 2;
                    continue;
                }
                b'H' | b'W' | b'f' | b'F' | b'C' | b'c' | b'T' | b'Q' | b'A' | b'p' | b'N' => {
                    if let Some(semi_rel) = raw[idx + 2..].find(';') {
                        let tok = raw[idx + 2..idx + 2 + semi_rel].trim();
                        if code == b'H' && !got_h {
                            if let Some(mult_s) = tok.strip_suffix('x').or_else(|| tok.strip_suffix('X')) {
                                if let Ok(mv) = mult_s.parse::<f64>() {
                                    if mv > 0.15 && mv <= 60.0 {
                                        h_eff = base_h * mv;
                                        got_h = true;
                                    }
                                }
                            } else if let Ok(hv) = tok.parse::<f64>() {
                                if hv > (base_h * 0.15).max(1e-6) && hv <= (base_h * 60.0).max(500.0) {
                                    h_eff = hv;
                                    got_h = true;
                                }
                            }
                        } else if code == b'W' && !got_w {
                            if let Some(mult_s) = tok.strip_suffix('x').or_else(|| tok.strip_suffix('X')) {
                                if let Ok(mv) = mult_s.parse::<f64>() {
                                    if mv > 0.20 && mv <= 3.0 {
                                        wf = (base_wf * mv).clamp(0.25, 2.0);
                                        got_w = true;
                                    }
                                }
                            } else if let Ok(wv) = tok.parse::<f64>() {
                                if wv > 0.20 && wv <= 3.0 {
                                    wf = wv.clamp(0.25, 2.0);
                                    got_w = true;
                                }
                            }
                        }
                        idx += 2 + semi_rel + 1;
                        continue;
                    }
                }
                _ => break,
            }
        }
        // Reached first visible character -> stop scanning for paragraph-level overrides!
        break;
    }
    (h_eff, wf)
}

pub fn strip_mtext_formatting(raw: &str) -> String {
    strip_mtext_formatting_with_font(raw, "")
}

pub fn strip_mtext_formatting_with_font(raw: &str, font_name: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    crate::decode_ctx::DocDecodeCtx::default_western().strip_mtext(raw, font_name)
}

// ---------------------------------------------------------------------------
// Document loading (native DWG or DXF) with panic guard & Tianzheng probe
// ---------------------------------------------------------------------------
pub const MAX_SAFE_COORD: f64 = 1e15;
pub const DEFAULT_MAX_OLE_BYTES: usize = 64 * 1024 * 1024;

#[inline]
pub(crate) fn coord_is_valid(v: f64) -> bool {
    v.is_finite() && v.abs() <= MAX_SAFE_COORD
}

#[inline]
pub(crate) fn vec3_is_valid(v: &acadrust::Vector3) -> bool {
    coord_is_valid(v.x) && coord_is_valid(v.y) && coord_is_valid(v.z)
}

#[inline]
pub(crate) fn vec2_is_valid(v: &acadrust::Vector2) -> bool {
    coord_is_valid(v.x) && coord_is_valid(v.y)
}

pub(crate) fn entity_has_invalid_coords(e: &EntityType) -> bool {
    match e {
        EntityType::Line(ln) => !vec3_is_valid(&ln.start) || !vec3_is_valid(&ln.end),
        EntityType::Point(p) => !vec3_is_valid(&p.location),
        EntityType::Circle(c) => !vec3_is_valid(&c.center) || !coord_is_valid(c.radius),
        EntityType::Arc(a) => {
            !vec3_is_valid(&a.center)
                || !coord_is_valid(a.radius)
                || !a.start_angle.is_finite()
                || !a.end_angle.is_finite()
        }
        EntityType::Ellipse(el) => {
            !vec3_is_valid(&el.center)
                || !vec3_is_valid(&el.major_axis)
                || !el.minor_axis_ratio.is_finite()
        }
        EntityType::LwPolyline(lp) => {
            !coord_is_valid(lp.elevation)
                || lp.vertices.iter().any(|v| !vec2_is_valid(&v.location) || !v.bulge.is_finite())
        }
        EntityType::Polyline2D(p) => {
            !coord_is_valid(p.elevation)
                || p.vertices.iter().any(|v| !vec3_is_valid(&v.location) || !v.bulge.is_finite())
        }
        EntityType::Polyline3D(p) => p.vertices.iter().any(|v| !vec3_is_valid(&v.position)),
        EntityType::Spline(sp) => {
            sp.control_points.iter().any(|p| !vec3_is_valid(p))
                || sp.fit_points.iter().any(|p| !vec3_is_valid(p))
        }
        EntityType::Text(t) => !vec3_is_valid(&t.insertion_point) || !coord_is_valid(t.height),
        EntityType::MText(m) => !vec3_is_valid(&m.insertion_point) || !coord_is_valid(m.height),
        EntityType::AttributeEntity(a) => {
            !vec3_is_valid(&a.insertion_point) || !coord_is_valid(a.height)
        }
        EntityType::AttributeDefinition(a) => {
            !vec3_is_valid(&a.insertion_point) || !coord_is_valid(a.height)
        }
        other if cad_kernel::is_insert(other) => {
            let ins = cad_kernel::as_insert(other).unwrap();
            !vec3_is_valid(&ins.insert_point)
                || !coord_is_valid(ins.x_scale())
                || !coord_is_valid(ins.y_scale())
                || !coord_is_valid(ins.z_scale())
        }
        EntityType::Solid(s) => {
            !vec3_is_valid(&s.first_corner)
                || !vec3_is_valid(&s.second_corner)
                || !vec3_is_valid(&s.third_corner)
                || !vec3_is_valid(&s.fourth_corner)
        }
        EntityType::Face3D(f) => {
            !vec3_is_valid(&f.first_corner)
                || !vec3_is_valid(&f.second_corner)
                || !vec3_is_valid(&f.third_corner)
                || !vec3_is_valid(&f.fourth_corner)
        }
        EntityType::Leader(ld) => ld.vertices.iter().any(|v| !vec3_is_valid(v)),
        EntityType::Ray(r) => !vec3_is_valid(&r.base_point) || !vec3_is_valid(&r.direction),
        EntityType::XLine(x) => !vec3_is_valid(&x.base_point) || !vec3_is_valid(&x.direction),
        EntityType::Ole2Frame(o) => {
            !vec3_is_valid(&o.upper_left_corner) || !vec3_is_valid(&o.lower_right_corner)
        }
        _ => false,
    }
}


