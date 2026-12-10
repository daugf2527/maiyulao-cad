//! cadpeek._rust_core — Native Rust DWG/DXF parsing, extraction, geometry & stats engine.
//!
//! Uses `acadrust` for native binary DWG (AC1009..AC1032) and ASCII/binary DXF parsing,
//! memory-budgeted LRU caches, streaming zero-cache `batch`, and `malloc_trim(0)` on Linux PyO3
//! (the standalone `maiyulao-cad` CLI additionally uses `mimalloc` on Linux/macOS/Windows, and Bionic Scudo on Android).

pub mod advanced_tables;
pub mod batch_frames;
#[cfg(feature = "cli")]
pub mod cli_schema;
pub mod ctb;
pub mod domains;
pub mod fidelity_ext;
pub(crate) mod hatch_table;
pub mod health_annotate;
pub mod mcp_stdio;
pub mod pdf_export;
pub mod protocol;
pub mod render;
pub mod rich_ir;
pub mod scene_ir;
pub mod shx_font;
pub mod svg_labels;
pub mod symbol_match;
pub mod tiles;
pub mod topology;

use acadrust::entities::{AttachmentPoint, Entity, TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, Color, DwgReader, DxfReader, EntityType, Handle};
#[cfg(feature = "python")]
use pyo3::exceptions::{PyFileNotFoundError, PyRuntimeError, PyValueError};
#[cfg(feature = "python")]
use pyo3::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

/// Unified MINSERT row/column expansion cap across all extraction, Scene-IR & render pipelines.
pub const MAX_MINSERT_GRID: usize = 200;

/// Unified nested BLOCK / XREF recursion depth cap across all traversal pipelines.
pub const MAX_BLOCK_DEPTH: usize = 64;

/// Result of the single-source-of-truth block recursion guard (`check_block_expand`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockExpandGuard {
    Allow,
    EmptyName,
    DepthExceeded,
    CycleDetected,
}

/// Unified depth & case-insensitive cycle check before descending into a block definition.
///
/// Convention: `depth` is the number of INSERT levels already entered (Model/PaperSpace = 0).
/// Expanding levels `0..MAX_BLOCK_DEPTH` allows exactly `MAX_BLOCK_DEPTH` (64) nested INSERTs
/// across every pipeline (`inspect`, `query`, `measure`, `render`, `audit`, domain packs).
#[inline]
pub(crate) fn check_block_expand(
    depth: usize,
    block_name: &str,
    stack: &[String],
) -> BlockExpandGuard {
    if block_name.is_empty() {
        return BlockExpandGuard::EmptyName;
    }
    if depth >= MAX_BLOCK_DEPTH {
        return BlockExpandGuard::DepthExceeded;
    }
    if stack.iter().any(|s| s.eq_ignore_ascii_case(block_name)) {
        return BlockExpandGuard::CycleDetected;
    }
    BlockExpandGuard::Allow
}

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
                EntityType::Insert(ins) => {
                    for att in &ins.attributes {
                        if !att.flags.invisible && att.height.is_finite() && att.height.abs() > 1e-6 {
                            out.push(att.height.abs() * scale_est);
                        }
                    }
                    if check_block_expand(depth, &ins.block_name, stack) == BlockExpandGuard::Allow {
                        if let Some(br) = doc.block_records.get(&ins.block_name) {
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

pub fn maybe_trim_heap(entities: usize) {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if entities > 50_000 {
        unsafe {
            malloc_trim(0);
        }
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let _ = entities;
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

fn format_cad_num(v: f64) -> String {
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
    if depth > MAX_BLOCK_DEPTH || h.is_null() {
        return String::new();
    }
    match doc.objects.get(&h) {
        Some(ObjectType::Field(f)) => {
            let s = strip_mtext_formatting(&f.value_string);
            if !s.is_empty() {
                return s;
            }
            let d = strip_mtext_formatting(f.value.display());
            if !d.is_empty() {
                return d;
            }
            if matches!(
                f.value.value_type,
                acadrust::entities::CellValueType::Long | acadrust::entities::CellValueType::Double
            ) && f.value.numeric_value.is_finite()
            {
                return format_cad_num(f.value.numeric_value);
            }
            let mut parts = Vec::new();
            for &ch in &f.child_fields {
                let cs = resolve_field_object_text(doc, ch, depth + 1);
                if !cs.is_empty() {
                    parts.push(cs);
                }
            }
            parts.join("")
        }
        Some(ObjectType::FieldList(fl)) => {
            let mut parts = Vec::new();
            for &ch in &fl.fields {
                let cs = resolve_field_object_text(doc, ch, depth + 1);
                if !cs.is_empty() {
                    parts.push(cs);
                }
            }
            parts.join(" ")
        }
        _ => String::new(),
    }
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
    if let Some(br) = doc.block_records.get(&ins.block_name) {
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

/// Extract structured `ACAD_FIELD` formula/reference records from `doc.objects`.
pub(crate) fn collect_dynamic_fields_rs(doc: &CadDocument) -> Vec<DynamicFieldItem> {
    const MAX_FIELDS: usize = 4096;
    let mut out = Vec::new();
    for obj in doc.objects.values() {
        let ObjectType::Field(f) = obj else {
            continue;
        };
        let value = resolve_field_object_text(doc, f.handle, 0);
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
    let mut parts: Vec<String> = Vec::new();
    for content in &cell.contents {
        let mut piece = strip_mtext_formatting(content.value.display());
        if piece.is_empty() {
            if let Some(fh) = content.field_handle {
                piece = resolve_field_object_text(doc, fh, 0);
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

fn is_cjk_engineering_font(font_name: &str, raw: &str) -> bool {
    let f = font_name.trim().to_ascii_lowercase();
    if f.is_empty() {
        return raw.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
    }
    let stem = f
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&f)
        .trim_end_matches(".shx");
    matches!(
        stem,
        "tssdeng"
            | "tssdchn"
            | "sjqy"
            | "hztxt"
            | "gbenor"
            | "gbcbig"
            | "chineset"
            | "hzdx"
            | "ht"
            | "romans_c"
    ) || stem.contains("tssd")
        || stem.contains("sjqy")
        || stem.contains("hztxt")
        || stem.contains("gbenor")
        || stem.contains("gbcbig")
        || stem.contains("cjk")
        || stem.starts_with("hz")
        || font_name.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

pub fn decode_cad_text_with_font_rs(raw: &str, font_name: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut s = raw
        .replace("%%130", "Φ(Ⅰ)")
        .replace("%%131", "Φ(Ⅱ)")
        .replace("%%132", "Φ(Ⅲ)")
        .replace("%%133", "Φ(Ⅳ)")
        .replace("%%134", "Φ(R)");
    // Raw SHX single-byte rebar codes (tssdeng/sjqy: 0x82=130..0x86=134)
    // Only translate for Chinese engineering SHX / legacy CJK styles so Latin/English styles stay intact.
    if is_cjk_engineering_font(font_name, raw) {
        s = s
            .replace('\u{0082}', "Φ(Ⅰ)")
            .replace('\u{0083}', "Φ(Ⅱ)")
            .replace('\u{0084}', "Φ(Ⅲ)")
            .replace('\u{0085}', "Φ(Ⅳ)")
            .replace('\u{0086}', "Φ(R)");
    }
    s = s
        .replace("%%c", "Ø")
        .replace("%%C", "Ø")
        .replace("%%d", "°")
        .replace("%%D", "°")
        .replace("%%p", "±")
        .replace("%%P", "±")
        .replace("%%176", "°")
        .replace("%%177", "±")
        .replace("%%178", "²")
        .replace("%%179", "³")
        .replace("%%216", "Ø")
        .replace("%%248", "ø")
        .replace("%%%", "%")
        .replace("%%u", "")
        .replace("%%U", "")
        .replace("%%o", "")
        .replace("%%O", "");

    // Decode \M+5XXXX (AutoCAD GBK / CP936 hex escapes) via encoding_rs::GB18030
    if s.contains("\\M+5") || s.contains("\\m+5") {
        let chars: Vec<char> = s.chars().collect();
        let mut out = String::with_capacity(s.len());
        let mut i = 0;
        while i < chars.len() {
            if i + 7 < chars.len()
                && chars[i] == '\\'
                && (chars[i + 1] == 'M' || chars[i + 1] == 'm')
                && chars[i + 2] == '+'
                && chars[i + 3] == '5'
            {
                let hex: String = chars[i + 4..i + 8].iter().collect();
                if let Ok(val) = u16::from_str_radix(&hex, 16) {
                    let bytes = [(val >> 8) as u8, (val & 0xFF) as u8];
                    let (decoded, _) = encoding_rs::GB18030.decode_without_bom_handling(&bytes);
                    out.push_str(&decoded);
                    i += 8;
                    continue;
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        s = out;
    }

    // Decode \U+XXXX Unicode escapes
    if s.contains("\\U+") || s.contains("\\u+") {
        let chars: Vec<char> = s.chars().collect();
        let mut out = String::with_capacity(s.len());
        let mut i = 0;
        while i < chars.len() {
            if i + 6 < chars.len()
                && chars[i] == '\\'
                && (chars[i + 1] == 'U' || chars[i + 1] == 'u')
                && chars[i + 2] == '+'
            {
                let hex: String = chars[i + 3..i + 7].iter().collect();
                if let Ok(cp) = u32::from_str_radix(&hex, 16) {
                    if let Some(ch) = char::from_u32(cp) {
                        out.push(ch);
                        i += 7;
                        continue;
                    }
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        s = out;
    }
    if s.bytes()
        .any(|b| b == 0x7f || (b < 0x20 && b != b'\n' && b != b'\r' && b != b'\t'))
    {
        s = s
            .chars()
            .filter(|&c| {
                let u = c as u32;
                u != 0x7f && (u >= 0x20 || c == '\n' || c == '\r' || c == '\t')
            })
            .collect();
    }
    s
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

fn map_unicode_superscript(s: &str) -> Option<String> {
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

fn map_unicode_subscript(s: &str) -> Option<String> {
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
    let decoded = decode_cad_text_with_font_rs(raw, font_name);
    let chars: Vec<char> = decoded.chars().collect();
    let mut out = String::with_capacity(decoded.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '{' || c == '}' {
            i += 1;
            continue;
        }
        // Raw CR/LF bytes inside binary DWG MTEXT are soft line-wraps (DXF writers strip them,
        // preserving only explicit `\P` paragraph breaks). Drop soft wraps between CJK/punctuation
        // and replace Latin-word--Latin-word soft wraps with a single space so DWG == DXF.
        if c == '\r' || c == '\n' {
            i += 1;
            while i < chars.len() && (chars[i] == '\r' || chars[i] == '\n') {
                i += 1;
            }
            if out.chars().last().is_some_and(|p| p.is_ascii_alphanumeric())
                && chars.get(i).copied().is_some_and(|n| n.is_ascii_alphanumeric())
            {
                out.push(' ');
            }
            continue;
        }
        if c == '\\' && i + 1 < chars.len() {
            let n = chars[i + 1];
            match n {
                'P' | 'p' => {
                    if n == 'p' {
                        // Paragraph property \px...;
                        i += 2;
                        while i < chars.len() && chars[i] != ';' {
                            i += 1;
                        }
                        if i < chars.len() {
                            i += 1;
                        }
                    } else {
                        out.push('\n');
                        i += 2;
                    }
                    continue;
                }
                '~' => {
                    out.push(' ');
                    i += 2;
                    continue;
                }
                '\\' | '{' | '}' => {
                    out.push(n);
                    i += 2;
                    continue;
                }
                'L' | 'l' | 'O' | 'o' | 'K' | 'k' => {
                    i += 2;
                    continue;
                }
                'S' | 's' => {
                    // Stacked fraction \Snum/den; or superscript \S3^ ; or subscript \S ^2; or tolerance \S+0.02^-0.02;
                    i += 2;
                    let start = i;
                    while i < chars.len() && chars[i] != ';' {
                        i += 1;
                    }
                    let frac: String = chars[start..i].iter().collect();
                    let cleaned = if let Some((num, den)) = frac.split_once('^') {
                        let nt = num.trim();
                        let dt = den.trim();
                        if dt.is_empty() {
                            map_unicode_superscript(nt).unwrap_or_else(|| nt.to_string())
                        } else if nt.is_empty() {
                            map_unicode_subscript(dt).unwrap_or_else(|| dt.to_string())
                        } else if let (Some(pos), Some(neg)) = (nt.strip_prefix('+'), dt.strip_prefix('-')) {
                            if !pos.is_empty() && pos == neg {
                                format!("±{}", pos)
                            } else {
                                format!("{}/{}", nt, dt)
                            }
                        } else {
                            format!("{}/{}", nt, dt)
                        }
                    } else if let Some((num, den)) = frac.split_once('#') {
                        let nt = num.trim();
                        let dt = den.trim();
                        if dt.is_empty() {
                            map_unicode_superscript(nt).unwrap_or_else(|| nt.to_string())
                        } else {
                            format!("{}/{}", nt, dt)
                        }
                    } else {
                        frac.trim().to_string()
                    };
                    // Prevent stacked tolerance gluing onto nominal diameter (e.g. `Ø201` + `0/-0.25` -> `Ø201 0/-0.25`, NOT `Ø2010/-0.25`!)
                    if out.chars().last().is_some_and(|ch| ch.is_ascii_digit())
                        && cleaned.chars().next().is_some_and(|ch| ch.is_ascii_digit())
                    {
                        out.push(' ');
                    }
                    out.push_str(&cleaned);
                    if i < chars.len() {
                        i += 1;
                    }
                    continue;
                }
                'f' | 'F' | 'h' | 'H' | 'C' | 'c' | 'w' | 'W' | 't' | 'T' | 'q' | 'Q' | 'a'
                | 'A' | 'n' | 'N' | 'x' | 'X' => {
                    i += 2;
                    while i < chars.len() && chars[i] != ';' {
                        i += 1;
                    }
                    if i < chars.len() {
                        i += 1;
                    }
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
        i += 1;
    }
    // Collapse horizontal runs of whitespace while preserving \P line breaks cleanly
    let mut lines: Vec<String> = Vec::new();
    for raw_line in out.replace('\r', "").split('\n') {
        let mut collapsed = String::with_capacity(raw_line.len());
        let mut prev_ws = true;
        for ch in raw_line.chars() {
            if ch.is_whitespace() {
                if !prev_ws {
                    collapsed.push(' ');
                    prev_ws = true;
                }
            } else {
                collapsed.push(ch);
                prev_ws = false;
            }
        }
        let trimmed = collapsed.trim();
        if !trimmed.is_empty() {
            lines.push(trimmed.to_string());
        }
    }
    lines.join("\n")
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
fn vec3_is_valid(v: &acadrust::Vector3) -> bool {
    coord_is_valid(v.x) && coord_is_valid(v.y) && coord_is_valid(v.z)
}

#[inline]
fn vec2_is_valid(v: &acadrust::Vector2) -> bool {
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
        EntityType::Insert(ins) => {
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

#[derive(Serialize, Clone, Default)]
pub struct ProbeInfo {
    pub version_code: Option<String>,
    pub tianzheng_suspected: bool,
    pub tianzheng_markers: Vec<String>,
    pub file_size_bytes: u64,
    pub skipped_records: usize,
    pub recovered_errors: usize,
    pub unknown_entities: usize,
    pub extended_entities: usize,
    pub diag_count: usize,
    #[serde(default)]
    pub invalid_entities: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalid_entity_samples: Vec<String>,
}

fn scan_file_header(path: &Path) -> (Option<String>, bool, Vec<String>, u64) {
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut buf = vec![0u8; size.min(262_144) as usize];
    if let Ok(mut f) = File::open(path) {
        let _ = f.read_exact(&mut buf);
    }
    let version_code = if buf.len() >= 6 && &buf[0..4] == b"AC10" {
        Some(String::from_utf8_lossy(&buf[0..6]).into_owned())
    } else {
        None
    };
    let mut markers = Vec::new();
    for needle in [b"TCH_".as_slice(), b"TArch", b"TDbSym", b"TIANZHENG"] {
        if buf.windows(needle.len()).any(|w| w == needle) {
            markers.push(String::from_utf8_lossy(needle).into_owned());
        }
    }
    let tz = !markers.is_empty();
    (version_code, tz, markers, size)
}

/// Default ceiling on the number of entities that INSERT/MINSERT expansion may produce for a
/// single drawing. Real drawings stay orders of magnitude below this (largest public sample:
/// ~43k expanded entities); a few-KB nested-block "decompression bomb" (e.g. 4 inserts per block,
/// 12 levels = 16.7M leaves) would otherwise drive every expansion pipeline to unbounded memory.
/// Override with `MAIYULAO_CAD_MAX_EXPANDED=<n>` (0 disables the guard).
pub const DEFAULT_MAX_EXPANDED_ENTITIES: u64 = 2_000_000;

fn max_expanded_entities() -> u64 {
    std::env::var("MAIYULAO_CAD_MAX_EXPANDED")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_MAX_EXPANDED_ENTITIES)
}

/// Upper-bound estimate of the entities produced by fully expanding every layout's INSERT /
/// MINSERT tree (memoized per block, cycle-safe, saturating, using the unified `check_block_expand`
/// depth & cycle guard). Cost is O(entities + blocks), running before any geometry materialization.
pub fn estimate_expanded_entities(doc: &CadDocument) -> u64 {
    fn entity_cost(
        doc: &CadDocument,
        e: &EntityType,
        depth: usize,
        memo: &mut HashMap<String, u64>,
        stack: &mut Vec<String>,
    ) -> (u64, bool) {
        match e {
            EntityType::Insert(ins) => {
                let reps = (ins.column_count.max(1) as u64).saturating_mul(ins.row_count.max(1) as u64);
                let (per, hit_limit) = block_cost(doc, &ins.block_name, depth, memo, stack);
                let cost = 1u64
                    .saturating_add(reps.saturating_mul(per))
                    .saturating_add(ins.attributes.len() as u64);
                (cost, hit_limit)
            }
            _ => (1, false),
        }
    }
    fn block_cost(
        doc: &CadDocument,
        name: &str,
        depth: usize,
        memo: &mut HashMap<String, u64>,
        stack: &mut Vec<String>,
    ) -> (u64, bool) {
        match check_block_expand(depth, name, stack) {
            BlockExpandGuard::Allow => {}
            BlockExpandGuard::DepthExceeded | BlockExpandGuard::CycleDetected => {
                return (1, true);
            }
            BlockExpandGuard::EmptyName => return (0, false),
        }
        let key = name.to_ascii_lowercase();
        if let Some(&v) = memo.get(&key) {
            return (v, false);
        }
        stack.push(name.to_string());
        let mut total: u64 = 0;
        let mut any_limit = false;
        if let Some(br) = doc.block_records.get(name) {
            for &h in &br.entity_handles {
                if let Some(be) = doc.get_entity(h) {
                    let (c, lim) = entity_cost(doc, be, depth + 1, memo, stack);
                    total = total.saturating_add(c);
                    if lim {
                        any_limit = true;
                    }
                }
            }
        }
        stack.pop();
        if !any_limit {
            memo.insert(key, total);
        }
        (total, any_limit)
    }
    let mut memo: HashMap<String, u64> = HashMap::new();
    let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 1);
    let mut total: u64 = 0;
    for br in doc.block_records.iter() {
        let up = br.name.to_ascii_uppercase();
        if !(up.starts_with("*MODEL_SPACE") || up.starts_with("*PAPER_SPACE")) {
            continue;
        }
        for &h in &br.entity_handles {
            if let Some(e) = doc.get_entity(h) {
                let (c, _) = entity_cost(doc, e, 0, &mut memo, &mut stack);
                total = total.saturating_add(c);
            }
        }
    }
    total
}

/// Fail fast (before any pipeline expands blocks) when the expansion estimate exceeds the budget.
pub fn check_expansion_budget(doc: &CadDocument) -> Result<u64, String> {
    let est = estimate_expanded_entities(doc);
    let budget = max_expanded_entities();
    if budget > 0 && est > budget {
        return Err(format!(
            "ExpansionBudgetExceeded: block (INSERT/MINSERT) expansion would produce ~{est} entities, \
             above the safety budget of {budget}; the file may be a nested-block bomb. \
             Set MAIYULAO_CAD_MAX_EXPANDED to raise or 0 to disable."
        ));
    }
    Ok(est)
}

fn max_ole_bytes() -> usize {
    std::env::var("MAIYULAO_CAD_MAX_OLE_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_MAX_OLE_BYTES)
}

/// Fail fast when an embedded OLE2FRAME payload exceeds the safety byte budget.
pub fn check_ole_budget(doc: &CadDocument) -> Result<(), String> {
    let limit = max_ole_bytes();
    if limit == 0 {
        return Ok(());
    }
    for e in doc.entities() {
        if let EntityType::Ole2Frame(ole) = e {
            let n = ole.encoded_payload().len();
            if n > limit {
                return Err(format!(
                    "ResourceLimitExceeded: OLE2FRAME payload size ({n} bytes) exceeds safety budget ({limit} bytes). \
                     Set MAIYULAO_CAD_MAX_OLE_BYTES to raise or 0 to disable."
                ));
            }
        }
    }
    Ok(())
}

/// Fast pre-flight scan of ASCII DXF files to block known upstream `acadrust-0.6.9` crashers /
/// allocation bombs before handing the file to `DxfReader`:
/// - Negative LTYPE group 73 (#864 panic via `i16 as usize` capacity overflow)
/// - Absurd declared counts on LTYPE / ACAD_TABLE / TABLECONTENT / ACDBASSOC* (#862 / #866)
/// - Oversized OLE2FRAME declared lengths or hex payloads (#980 / #1047)
fn check_dxf_preflight_limits(path: &Path) -> Result<(), String> {
    use std::io::{BufRead, BufReader};

    let f = File::open(path).map_err(|e| format!("DxfReadError: {e}"))?;
    let mut reader = BufReader::with_capacity(64 * 1024, f);
    let mut first_line = String::new();
    let n = reader.read_line(&mut first_line).unwrap_or(0);
    if n == 0 || first_line.starts_with("AutoCAD Binary DXF") {
        return Ok(());
    }

    let ole_limit = max_ole_bytes();
    const MAX_DECLARED_COUNT: i64 = 1_000_000;
    const MAX_LTYPE_ELEMS: i64 = 100_000;

    let mut cur_kind = String::new();
    let mut cur_ole_bytes: usize = 0;
    let mut code_line = first_line;
    let mut val_line = String::new();

    loop {
        val_line.clear();
        let vn = match reader.read_line(&mut val_line) {
            Ok(v) => v,
            Err(_) => break,
        };
        if vn == 0 {
            break;
        }
        if let Ok(code) = code_line.trim().parse::<i32>() {
            let val = val_line.trim();
            if code == 0 {
                cur_kind.clear();
                cur_kind.push_str(&val.to_ascii_uppercase());
                cur_ole_bytes = 0;
            } else if cur_kind == "LTYPE" && code == 73 {
                if let Ok(cnt) = val.parse::<i64>() {
                    if cnt < 0 {
                        return Err(format!(
                            "DxfReadError: invalid negative LTYPE element count (group 73 = {cnt})"
                        ));
                    }
                    if cnt > MAX_LTYPE_ELEMS {
                        return Err(format!(
                            "ResourceLimitExceeded: declared LTYPE element count ({cnt}) exceeds safety limit ({MAX_LTYPE_ELEMS})"
                        ));
                    }
                }
            } else if cur_kind == "OLE2FRAME" {
                if ole_limit > 0 {
                    if code == 90 {
                        if let Ok(declared) = val.parse::<i64>() {
                            if declared < 0 || (declared as usize) > ole_limit {
                                return Err(format!(
                                    "ResourceLimitExceeded: OLE2FRAME declared data length ({declared}) exceeds safety budget ({ole_limit} bytes)"
                                ));
                            }
                        }
                    } else if code == 310 {
                        cur_ole_bytes = cur_ole_bytes.saturating_add(val.len() / 2);
                        if cur_ole_bytes > ole_limit {
                            return Err(format!(
                                "ResourceLimitExceeded: OLE2FRAME hex payload exceeds safety budget ({ole_limit} bytes)"
                            ));
                        }
                    }
                }
            } else if (cur_kind == "ACAD_TABLE"
                || cur_kind == "TABLECONTENT"
                || cur_kind.starts_with("ACDBASSOC"))
                && matches!(code, 90 | 91 | 92 | 94)
            {
                if let Ok(cnt) = val.parse::<i64>() {
                    if cnt > MAX_DECLARED_COUNT {
                        return Err(format!(
                            "ResourceLimitExceeded: declared element count ({cnt}) in DXF {cur_kind} (group {code}) exceeds safety limit ({MAX_DECLARED_COUNT})"
                        ));
                    }
                }
            }
        }
        code_line.clear();
        match reader.read_line(&mut code_line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
    Ok(())
}

pub fn load_cad_doc(path: &Path) -> Result<(CadDocument, ProbeInfo), String> {
    if !path.exists() {
        return Err(format!("FileNotFound: {}", path.display()));
    }
    let (ver, tz, markers, size) = scan_file_header(path);
    if size == 0 {
        return Err(format!("EmptyFile: {}", path.display()));
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "dxf" {
        check_dxf_preflight_limits(path)?;
    }

    let res = panic::catch_unwind(AssertUnwindSafe(|| -> Result<(CadDocument, usize, usize, usize), String> {
        if ext == "dwg" {
            let mut r = DwgReader::from_file(path).map_err(|e| format!("{e}"))?;
            let out = r.read_with_stats().map_err(|e| format!("{e}"))?;
            Ok((
                out.document,
                out.stats.skipped_source_records,
                out.stats.recovered_errors,
                out.stats.diagnostics.len(),
            ))
        } else if ext == "dxf" {
            let r = DxfReader::from_file(path).map_err(|e| format!("{e}"))?;
            let out = r.read_with_stats().map_err(|e| format!("{e}"))?;
            Ok((
                out.document,
                out.stats.skipped_source_records,
                out.stats.recovered_errors,
                out.stats.diagnostics.len(),
            ))
        } else {
            Err(format!("Unsupported extension: .{ext}"))
        }
    }));

    match res {
        Err(_) => Err("acadrust panicked while reading CAD file".to_string()),
        Ok(Err(e)) => Err(e),
        Ok(Ok((doc, skipped, recovered, diag_count))) => {
            let mut tz = tz;
            let mut markers = markers;
            let mut seen_markers: HashSet<String> = markers.iter().cloned().collect();
            let mut unknown_entities = 0usize;
            let mut extended_entities = 0usize;
            let mut invalid_entities = 0usize;
            let mut invalid_entity_samples: Vec<String> = Vec::new();
            for e in doc.entities() {
                if entity_has_invalid_coords(e) {
                    invalid_entities += 1;
                    if invalid_entity_samples.len() < 16 {
                        invalid_entity_samples.push(format!(
                            "{:X}:{}",
                            e.common().handle.value(),
                            dxftype_name(e)
                        ));
                    }
                }
                match e {
                    EntityType::Unknown(u) => {
                        unknown_entities += 1;
                        let up = u.dxf_name.to_ascii_uppercase();
                        if up.starts_with("TCH_")
                            || up.starts_with("TDB")
                            || up.contains("TARCH")
                            || up.contains("TIANZHENG")
                        {
                            tz = true;
                            if seen_markers.insert(u.dxf_name.clone()) && markers.len() < 16 {
                                markers.push(u.dxf_name.clone());
                            }
                        }
                    }
                    EntityType::Extended(ext) => {
                        extended_entities += 1;
                        if let acadrust::entities::ExtendedEntityData::Proxy(ref p) = ext.data {
                            let up = p.dxf_subclass.to_ascii_uppercase();
                            if up.starts_with("TCH_")
                                || up.starts_with("TDB")
                                || up.contains("TARCH")
                                || up.contains("TIANZHENG")
                            {
                                tz = true;
                                if seen_markers.insert(p.dxf_subclass.clone()) && markers.len() < 16 {
                                    markers.push(p.dxf_subclass.clone());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            let probe = ProbeInfo {
                version_code: ver,
                tianzheng_suspected: tz,
                tianzheng_markers: markers,
                file_size_bytes: size,
                skipped_records: skipped,
                recovered_errors: recovered,
                unknown_entities,
                extended_entities,
                diag_count,
                invalid_entities,
                invalid_entity_samples,
            };
            check_expansion_budget(&doc)?;
            check_ole_budget(&doc)?;
            Ok((doc, probe))
        }
    }
}

// ---------------------------------------------------------------------------
// Thread-safe 8-slot + byte-budgeted LRU CadDocument cache (keyed by path + mtime + size)
// ---------------------------------------------------------------------------
const DOC_CACHE_CAP: usize = 8;
const DEFAULT_DOC_CACHE_MB: usize = 192;
const TRIM_EVICT_THRESHOLD_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct CachedCadDoc {
    pub doc: Arc<CadDocument>,
    pub probe: ProbeInfo,
}

pub(crate) fn parse_cache_budget_bytes(env_var: &str, default_mb: usize) -> usize {
    let mb = std::env::var(env_var)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(default_mb);
    mb.saturating_mul(1024 * 1024)
}

#[inline]
pub(crate) fn estimate_doc_bytes(file_size_bytes: u64, entity_count: usize) -> usize {
    let by_file = usize::try_from(file_size_bytes)
        .unwrap_or(usize::MAX)
        .saturating_mul(10);
    let by_entities = entity_count.saturating_mul(400);
    by_file.max(by_entities)
}

struct DocCacheEntry {
    canon_path: String,
    raw_path: String,
    size: u64,
    mtime_ns: u128,
    fingerprint: u64,
    est_bytes: usize,
    cached: Arc<CachedCadDoc>,
}

struct DocLruCache {
    entries: Vec<DocCacheEntry>,
}

impl DocLruCache {
    fn new() -> Self {
        Self {
            entries: Vec::with_capacity(DOC_CACHE_CAP),
        }
    }

    fn total_bytes(&self) -> usize {
        self.entries.iter().fold(0usize, |acc, e| acc.saturating_add(e.est_bytes))
    }

    fn get_matching(
        &mut self,
        path: &Path,
        path_str: &str,
        canon_path: &str,
        size: u64,
        mtime_ns: u128,
    ) -> Option<Arc<CachedCadDoc>> {
        let idx = self.entries.iter().position(|e| {
            (e.canon_path == canon_path || e.raw_path == path_str) && e.size == size
        })?;
        if self.entries[idx].mtime_ns == mtime_ns {
            let entry = self.entries.remove(idx);
            let out = Arc::clone(&entry.cached);
            self.entries.push(entry);
            return Some(out);
        }
        let fp = fast_file_fingerprint(path, size);
        if fp == self.entries[idx].fingerprint {
            let mut entry = self.entries.remove(idx);
            entry.mtime_ns = mtime_ns;
            let out = Arc::clone(&entry.cached);
            self.entries.push(entry);
            return Some(out);
        }
        None
    }

    fn insert_with_budget(&mut self, entry: DocCacheEntry, budget_bytes: usize) -> Vec<DocCacheEntry> {
        let mut evicted = Vec::new();
        if let Some(old_idx) = self
            .entries
            .iter()
            .position(|e| e.canon_path == entry.canon_path || e.raw_path == entry.raw_path)
        {
            evicted.push(self.entries.remove(old_idx));
        }
        if budget_bytes == 0 {
            evicted.extend(self.entries.drain(..));
            return evicted;
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= DOC_CACHE_CAP
                || self.total_bytes().saturating_add(entry.est_bytes) > budget_bytes)
        {
            evicted.push(self.entries.remove(0));
        }
        self.entries.push(entry);
        evicted
    }
}

static CORE_DOC_CACHE: OnceLock<Mutex<DocLruCache>> = OnceLock::new();

#[cfg(test)]
pub(crate) fn doc_cache_contains_path_for_test(path_str: &str) -> bool {
    let canon = fs::canonicalize(path_str)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path_str.to_string());
    CORE_DOC_CACHE
        .get()
        .and_then(|m| {
            m.lock().ok().map(|g| {
                g.entries
                    .iter()
                    .any(|e| e.raw_path == path_str || e.canon_path == canon)
            })
        })
        .unwrap_or(false)
}

pub(crate) fn fast_file_fingerprint(path: &Path, size: u64) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325 ^ size;
    let Ok(mut f) = File::open(path) else {
        return h;
    };
    let mut buf = [0u8; 16384];
    let offsets: [u64; 3] = if size <= 49152 {
        [0, size / 2, size.saturating_sub(16384)]
    } else {
        [0, size / 2, size - 16384]
    };
    for &off in &offsets {
        if f.seek(SeekFrom::Start(off)).is_ok() {
            if let Ok(n) = f.read(&mut buf) {
                for &b in &buf[..n] {
                    h ^= b as u64;
                    h = h.wrapping_mul(0x100000001b3);
                }
            }
        }
    }
    h
}

pub fn clear_cad_doc_cache() {
    let evicted = CORE_DOC_CACHE
        .get()
        .and_then(|m| m.lock().ok().map(|mut g| std::mem::take(&mut g.entries)))
        .unwrap_or_default();
    let large_evicted = evicted
        .iter()
        .any(|e| e.est_bytes >= TRIM_EVICT_THRESHOLD_BYTES);
    drop(evicted);
    if large_evicted {
        maybe_trim_heap(60_000);
    }
}

pub fn load_cad_doc_cached_with_hit(path_str: &str) -> Result<(Arc<CachedCadDoc>, bool), String> {
    let path = Path::new(path_str);
    let meta = fs::metadata(path).map_err(|_| format!("FileNotFound: {}", path.display()))?;
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let canon_path = fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path_str.to_string());

    let budget_bytes = parse_cache_budget_bytes("CADPEEK_DOC_CACHE_MB", DEFAULT_DOC_CACHE_MB);
    let cell = CORE_DOC_CACHE.get_or_init(|| Mutex::new(DocLruCache::new()));
    if budget_bytes > 0 {
        if let Ok(mut guard) = cell.lock() {
            if let Some(hit) = guard.get_matching(path, path_str, &canon_path, size, mtime_ns) {
                return Ok((hit, true));
            }
        }
    }

    let fp = fast_file_fingerprint(path, size);
    let (doc, probe) = load_cad_doc(path)?;
    let est_bytes = estimate_doc_bytes(size, doc.entities().count());
    let cached = Arc::new(CachedCadDoc {
        doc: Arc::new(doc),
        probe,
    });
    let evicted = if budget_bytes == 0 {
        cell.lock()
            .ok()
            .map(|mut guard| std::mem::take(&mut guard.entries))
            .unwrap_or_default()
    } else if let Ok(mut guard) = cell.lock() {
        guard.insert_with_budget(
            DocCacheEntry {
                canon_path,
                raw_path: path_str.to_string(),
                size,
                mtime_ns,
                fingerprint: fp,
                est_bytes,
                cached: Arc::clone(&cached),
            },
            budget_bytes,
        )
    } else {
        Vec::new()
    };
    let large_evicted = evicted
        .iter()
        .any(|e| e.est_bytes >= TRIM_EVICT_THRESHOLD_BYTES);
    drop(evicted);
    if large_evicted {
        maybe_trim_heap(60_000);
    }
    Ok((cached, false))
}

pub fn load_cad_doc_cached(path: &str) -> Result<Arc<CachedCadDoc>, String> {
    load_cad_doc_cached_with_hit(path).map(|(c, _)| c)
}

// ---------------------------------------------------------------------------
// Layer states, layout resolution, UCS rotation & OCS helpers
// ---------------------------------------------------------------------------
#[derive(Clone)]
pub struct LayerState {
    pub visible: bool,
    pub aci: u16,
    pub linetype: String,
    pub lineweight_mm: Option<f64>,
}

pub fn build_layer_states(doc: &CadDocument) -> HashMap<String, LayerState> {
    let mut map = HashMap::with_capacity(doc.layers.len() + 2);
    for ly in doc.layers.iter() {
        let aci = ly.color.index().unwrap_or(7);
        let vis = ly.is_visible() && !ly.is_frozen() && !ly.is_off();
        let lt = if ly.line_type.is_empty() {
            "Continuous".to_string()
        } else {
            ly.line_type.clone()
        };
        let lw = ly.line_weight.millimeters().filter(|&v| v > 0.0);
        map.insert(
            ly.name.to_ascii_lowercase(),
            LayerState {
                visible: vis,
                aci,
                linetype: lt,
                lineweight_mm: lw,
            },
        );
    }
    map.entry("0".to_string()).or_insert(LayerState {
        visible: true,
        aci: 7,
        linetype: "Continuous".to_string(),
        lineweight_mm: None,
    });
    map
}

pub fn entity_is_visible(e: &EntityType, layer_states: &HashMap<String, LayerState>) -> bool {
    let c = e.common();
    if c.invisible {
        return false;
    }
    layer_states
        .get(&c.layer.to_ascii_lowercase())
        .map(|ls| ls.visible)
        .unwrap_or(true)
}

pub fn entity_aci_rs(e: &EntityType, layer_states: &HashMap<String, LayerState>) -> u16 {
    let c = e.common();
    match c.color {
        Color::ByLayer => layer_states
            .get(&c.layer.to_ascii_lowercase())
            .map(|ls| ls.aci)
            .unwrap_or(7),
        Color::ByBlock => 7,
        _ => c.color.index().unwrap_or(7),
    }
}

pub fn rot_xy(x: f64, y: f64, cos_a: f64, sin_a: f64) -> (f64, f64) {
    (x * cos_a - y * sin_a, x * sin_a + y * cos_a)
}

pub fn ocs_xy(normal_z: f64, x: f64, y: f64) -> (f64, f64) {
    if normal_z < -0.999 {
        (-x, y)
    } else {
        (x, y)
    }
}

/// Full AutoCAD Arbitrary Axis Algorithm: map an OCS point `(x, y, elevation)` with
/// extrusion `normal` to 2D world `(wx, wy)` (fast-pathing standard `(0, 0, ±1)` normals).
#[inline]
pub fn ocs_to_wcs_xy(normal: acadrust::types::Vector3, x: f64, y: f64, elevation: f64) -> (f64, f64) {
    let nx = normal.x;
    let ny = normal.y;
    let nz = normal.z;
    if nx.abs() < 1e-6 && ny.abs() < 1e-6 {
        return ocs_xy(nz, x, y);
    }
    let len_sq = nx * nx + ny * ny + nz * nz;
    if !len_sq.is_finite() || len_sq <= 1e-18 {
        return (x, y);
    }
    let inv = 1.0 / len_sq.sqrt();
    let (azx, azy, azz) = (nx * inv, ny * inv, nz * inv);
    let (rx, ry, rz) = if azx.abs() < (1.0 / 64.0) && azy.abs() < (1.0 / 64.0) {
        (0.0, 1.0, 0.0)
    } else {
        (0.0, 0.0, 1.0)
    };
    let ax0 = ry * azz - rz * azy;
    let ay0 = rz * azx - rx * azz;
    let az0 = rx * azy - ry * azx;
    let alen = (ax0 * ax0 + ay0 * ay0 + az0 * az0).sqrt();
    if alen <= 1e-12 {
        return ocs_xy(nz, x, y);
    }
    let (axx, axy, axz) = (ax0 / alen, ay0 / alen, az0 / alen);
    let ayx = azy * axz - azz * axy;
    let ayy = azz * axx - azx * axz;
    let wx = x * axx + y * ayx + elevation * azx;
    let wy = x * axy + y * ayy + elevation * azy;
    (wx, wy)
}

/// Canonical entity type label for text recovered from `ACAD_PROXY_ENTITY` AcGi streams.
#[inline]
pub(crate) fn proxy_text_etype(class_name: &str) -> &'static str {
    let up = class_name.trim().to_ascii_uppercase();
    if up == "ACDBMLEADER" || up == "MULTILEADER" || up == "MLEADER" {
        "MULTILEADER"
    } else {
        "ACAD_PROXY_TEXT"
    }
}

/// Sample a single bulge segment `(p0 -> p1, bulge)` in OCS 2D, appending intermediate points
/// (excluding `p0`, including `p1`) into `out`.
pub(crate) fn push_ocs_bulge_segment(
    out: &mut Vec<(f64, f64)>,
    p0: (f64, f64),
    p1: (f64, f64),
    bulge: f64,
) {
    if !bulge.is_finite() || bulge.abs() < 1e-6 {
        out.push(p1);
        return;
    }
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let chord = dx.hypot(dy);
    if chord < 1e-9 {
        out.push(p1);
        return;
    }
    let theta = 4.0 * bulge.atan();
    let half = 0.5 * theta;
    let sin_h = half.sin();
    if sin_h.abs() < 1e-9 {
        out.push(p1);
        return;
    }
    let r = (chord / (2.0 * sin_h)).abs();
    let d_perp = r * half.cos() * if bulge >= 0.0 { 1.0 } else { -1.0 };
    let mx = 0.5 * (p0.0 + p1.0);
    let my = 0.5 * (p0.1 + p1.1);
    let nx = -dy / chord;
    let ny = dx / chord;
    let cx = mx + nx * d_perp;
    let cy = my + ny * d_perp;
    let a0 = (p0.1 - cy).atan2(p0.0 - cx);
    let steps = ((theta.abs() / (std::f64::consts::PI / 18.0)).ceil() as usize).clamp(4, 32);
    for s in 1..=steps {
        let a = a0 + theta * (s as f64) / (steps as f64);
        out.push((cx + r * a.cos(), cy + r * a.sin()));
    }
}

/// Sample exact 2D WCS boundary points for a `HATCH` entity without inflating partial circular
/// or elliptic arcs into full `center ± radius` circles.
pub(crate) fn hatch_boundary_points_2d(h: &acadrust::entities::Hatch) -> Vec<(f64, f64)> {
    use acadrust::entities::BoundaryEdge;
    use std::f64::consts::TAU;

    let mut pts: Vec<(f64, f64)> = Vec::new();

    for path in &h.paths {
        let mut path_pts: Vec<(f64, f64)> = Vec::new();
        let mut push_ocs = |x: f64, y: f64| {
            if x.is_finite() && y.is_finite() {
                let (wx, wy) = ocs_to_wcs_xy(h.normal, x, y, h.elevation);
                if wx.is_finite() && wy.is_finite() {
                    path_pts.push((wx, wy));
                }
            }
        };
        for edge in &path.edges {
            match edge {
                BoundaryEdge::Polyline(hp) => {
                    let n = hp.vertices.len();
                    if n == 0 {
                        continue;
                    }
                    let mut local: Vec<(f64, f64)> = Vec::with_capacity(n + 8);
                    local.push((hp.vertices[0].x, hp.vertices[0].y));
                    let segs = if hp.is_closed { n } else { n.saturating_sub(1) };
                    for i in 0..segs {
                        let v0 = hp.vertices[i];
                        let v1 = hp.vertices[(i + 1) % n];
                        push_ocs_bulge_segment(&mut local, (v0.x, v0.y), (v1.x, v1.y), v0.z);
                    }
                    for (lx, ly) in local {
                        push_ocs(lx, ly);
                    }
                }
                BoundaryEdge::Line(l) => {
                    push_ocs(l.start.x, l.start.y);
                    push_ocs(l.end.x, l.end.y);
                }
                BoundaryEdge::CircularArc(a) => {
                    let r = a.radius.abs();
                    if !r.is_finite() || r <= 1e-12 || !a.start_angle.is_finite() || !a.end_angle.is_finite() {
                        continue;
                    }
                    let raw_span = a.end_angle - a.start_angle;
                    let mut sweep = raw_span.rem_euclid(TAU);
                    if raw_span.abs() >= TAU - 1e-6 || (sweep < 1e-9 && raw_span.abs() > 1e-9) {
                        sweep = TAU;
                    }
                    let steps = ((sweep * 8.0).ceil() as usize).clamp(4, 32);
                    for s in 0..=steps {
                        let frac = (s as f64) / (steps as f64);
                        let ang = if a.counter_clockwise {
                            a.start_angle + sweep * frac
                        } else {
                            -a.start_angle - sweep * frac
                        };
                        push_ocs(a.center.x + r * ang.cos(), a.center.y + r * ang.sin());
                    }
                }
                BoundaryEdge::EllipticArc(el) => {
                    let a_len = el.major_axis_endpoint.x.hypot(el.major_axis_endpoint.y);
                    if !a_len.is_finite()
                        || a_len <= 1e-12
                        || !el.minor_axis_ratio.is_finite()
                        || !el.start_angle.is_finite()
                        || !el.end_angle.is_finite()
                    {
                        continue;
                    }
                    let b_len = a_len * el.minor_axis_ratio.abs();
                    let rot = el.major_axis_endpoint.y.atan2(el.major_axis_endpoint.x);
                    let (cr, sr) = (rot.cos(), rot.sin());
                    let raw_span = el.end_angle - el.start_angle;
                    let mut sweep = raw_span.rem_euclid(TAU);
                    if raw_span.abs() >= TAU - 1e-6 || (sweep < 1e-9 && raw_span.abs() > 1e-9) {
                        sweep = TAU;
                    }
                    let steps = ((sweep * 8.0).ceil() as usize).clamp(4, 32);
                    for s in 0..=steps {
                        let frac = (s as f64) / (steps as f64);
                        let t = if el.counter_clockwise {
                            el.start_angle + sweep * frac
                        } else {
                            -el.start_angle - sweep * frac
                        };
                        let ex = a_len * t.cos();
                        let ey = b_len * t.sin();
                        push_ocs(
                            el.center.x + ex * cr - ey * sr,
                            el.center.y + ex * sr + ey * cr,
                        );
                    }
                }
                BoundaryEdge::Spline(sp) => {
                    if !sp.control_points.is_empty() {
                        for p in &sp.control_points {
                            push_ocs(p.x, p.y);
                        }
                    } else {
                        for p in &sp.fit_points {
                            push_ocs(p.x, p.y);
                        }
                    }
                }
            }
        }
        if path_pts.is_empty() {
            continue;
        }
        // Skip degenerate zero-extent boundary loops anywhere in coordinate space
        // (translation- and rotation-invariant; avoids ODA DXF zero-extent island artifacts).
        let mut px0 = f64::INFINITY;
        let mut py0 = f64::INFINITY;
        let mut px1 = f64::NEG_INFINITY;
        let mut py1 = f64::NEG_INFINITY;
        for &(x, y) in &path_pts {
            px0 = px0.min(x);
            py0 = py0.min(y);
            px1 = px1.max(x);
            py1 = py1.max(y);
        }
        if (px1 - px0).abs() <= 1e-9 && (py1 - py0).abs() <= 1e-9 {
            continue;
        }
        pts.extend(path_pts);
    }
    pts
}

pub fn dxftype_name(e: &EntityType) -> &'static str {
    match e {
        EntityType::Point(_) => "POINT",
        EntityType::Line(_) => "LINE",
        EntityType::Circle(_) => "CIRCLE",
        EntityType::Arc(_) => "ARC",
        EntityType::Ellipse(_) => "ELLIPSE",
        EntityType::Polyline(_) | EntityType::Polyline2D(_) | EntityType::Polyline3D(_) => "POLYLINE",
        EntityType::LwPolyline(_) => "LWPOLYLINE",
        EntityType::Text(_) => "TEXT",
        EntityType::MText(_) => "MTEXT",
        EntityType::Spline(_) => "SPLINE",
        EntityType::Helix(_) => "HELIX",
        EntityType::Dimension(_) => "DIMENSION",
        EntityType::Hatch(_) => "HATCH",
        EntityType::Solid(_) => "SOLID",
        EntityType::Face3D(_) => "3DFACE",
        EntityType::Insert(_) => "INSERT",
        EntityType::Ray(_) => "RAY",
        EntityType::XLine(_) => "XLINE",
        EntityType::Viewport(_) => "VIEWPORT",
        EntityType::AttributeDefinition(_) => "ATTDEF",
        EntityType::AttributeEntity(_) => "ATTRIB",
        EntityType::Leader(_) => "LEADER",
        EntityType::MultiLeader(_) => "MULTILEADER",
        EntityType::MLine(_) => "MLINE",
        EntityType::Mesh(_) => "MESH",
        EntityType::RasterImage(_) => "IMAGE",
        EntityType::Solid3D(_) => "3DSOLID",
        EntityType::Region(_) => "REGION",
        EntityType::Body(_) => "BODY",
        EntityType::Surface(_) => "SURFACE",
        EntityType::Table(_) => "ACAD_TABLE",
        EntityType::Tolerance(_) => "TOLERANCE",
        EntityType::PolyfaceMesh(_) => "POLYFACE",
        EntityType::Wipeout(_) => "WIPEOUT",
        EntityType::Shape(_) => "SHAPE",
        EntityType::Underlay(_) => "UNDERLAY",
        EntityType::Ole2Frame(_) => "OLE2FRAME",
        EntityType::PolygonMesh(_) => "POLYGONMESH",
        EntityType::Extended(_) => "ACAD_PROXY_ENTITY",
        EntityType::Unknown(_) => "UNKNOWN",
        _ => "OTHER",
    }
}

pub fn collect_layouts(doc: &CadDocument) -> Vec<(String, Handle)> {
    let mut layouts: Vec<(i16, String, Handle)> = Vec::new();
    for obj in doc.objects.values() {
        if let ObjectType::Layout(ly) = obj {
            layouts.push((ly.tab_order, ly.name.clone(), ly.block_record));
        }
    }
    layouts.sort_by_key(|(ord, _, _)| *ord);
    if layouts.is_empty() {
        if let Some(br) = doc.block_records.get("*Model_Space") {
            layouts.push((0, "Model".to_string(), br.handle));
        }
    }
    layouts.into_iter().map(|(_, n, h)| (n, h)).collect()
}

pub fn layout_entities<'a>(doc: &'a CadDocument, block_handle: Handle) -> Vec<&'a EntityType> {
    if let Some(br) = doc.block_records.iter().find(|b| b.handle == block_handle) {
        if !br.entity_handles.is_empty() {
            return br
                .entity_handles
                .iter()
                .filter_map(|h| doc.get_entity(*h))
                .collect();
        }
    }
    // Fallback by owner_handle scan
    doc.entities()
        .filter(|e| e.common().owner_handle == block_handle)
        .collect()
}

pub fn list_target_layouts_for_all(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (raw_name, br_h) in collect_layouts(doc) {
        let vis = layout_entities(doc, br_h)
            .into_iter()
            .filter(|e| entity_is_visible(e, layer_states))
            .count();
        if vis > 0 {
            out.push(raw_name);
        }
    }
    if out.is_empty() {
        out.push("Model".to_string());
    }
    out
}

pub fn list_target_layouts_for_all_file(path_str: &str) -> Result<Vec<String>, String> {
    let cached = load_cad_doc_cached(path_str)?;
    let ls = build_layer_states(&cached.doc);
    Ok(list_target_layouts_for_all(&cached.doc, &ls))
}

pub fn resolve_active_layout<'a>(
    doc: &'a CadDocument,
    layout_arg: &str,
    layer_states: &HashMap<String, LayerState>,
) -> Result<(String, Handle, Vec<&'a EntityType>, Vec<LayoutSummary>), String> {
    let all_layouts = collect_layouts(doc);
    let mut summaries = Vec::with_capacity(all_layouts.len());
    let mut cached_ents: Vec<(String, Handle, Vec<&'a EntityType>, usize, usize)> = Vec::new();

    for (raw_name, br_h) in all_layouts {
        let ents = layout_entities(doc, br_h);
        let mut vis = 0usize;
        let mut ann = 0usize;
        for e in &ents {
            if entity_is_visible(e, layer_states) {
                vis += 1;
                if matches!(
                    e,
                    EntityType::Text(_)
                        | EntityType::MText(_)
                        | EntityType::Dimension(_)
                        | EntityType::Table(_)
                        | EntityType::Insert(_)
                        | EntityType::MultiLeader(_)
                ) {
                    ann += 1;
                }
            }
        }
        summaries.push(LayoutSummary {
            name: decode_cad_text_rs(&raw_name),
            raw_name: raw_name.clone(),
            entities: vis,
            annotations: ann,
        });
        cached_ents.push((raw_name, br_h, ents, vis, ann));
    }

    if !layout_arg.is_empty() && !layout_arg.eq_ignore_ascii_case("auto") {
        for (raw_name, br_h, ents, _, _) in cached_ents {
            if raw_name == layout_arg || decode_cad_text_rs(&raw_name) == layout_arg {
                return Ok((raw_name, br_h, ents, summaries));
            }
        }
        let avail: Vec<String> = summaries.iter().map(|s| s.name.clone()).collect();
        return Err(format!("Layout '{layout_arg}' not found. Available: {avail:?}"));
    }

    // Auto selection:
    // 1. If Model has zero annotations and a PaperSpace layout has >10 entities, pick the richest PaperSpace.
    // 2. Hybrid draft-in-Model + plotted-sheet-in-PaperSpace heuristic: if Model has an extreme
    //    aspect ratio (>3.5, e.g. scattered side-by-side drafts without a standard sheet border)
    //    AND a PaperSpace layout has at least one active non-paper VIEWPORT plus >=10 visible
    //    PaperSpace entities (title block / border) with >=4 annotations, prefer that PaperSpace sheet.
    let model_idx = cached_ents
        .iter()
        .position(|(n, _, _, _, _)| n.eq_ignore_ascii_case("Model"));
    if let Some(mi) = model_idx {
        if cached_ents[mi].4 == 0 {
            if let Some((best_i, _)) = cached_ents
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != mi)
                .max_by_key(|(_, (_, _, ents, _, _))| ents.len())
            {
                if cached_ents[best_i].2.len() > 10 {
                    let (n, h, ents, _, _) = cached_ents.swap_remove(best_i);
                    return Ok((n, h, ents, summaries));
                }
            }
        } else {
            let best_ps_sheet = cached_ents
                .iter()
                .enumerate()
                .filter(|(i, (_, _, ents, vis, ann))| {
                    if *i == mi || *vis < 10 || *ann < 4 {
                        return false;
                    }
                    ents.iter().any(|e| match e {
                        EntityType::Viewport(vp) => {
                            vp.id != 1
                                && vp.width.abs() > 1e-3
                                && vp.height.abs() > 1e-3
                                && vp.view_height.abs() > 1e-3
                        }
                        _ => false,
                    })
                })
                .max_by_key(|(_, (_, _, _, vis, _))| *vis)
                .map(|(i, _)| i);

            if let Some(ps_i) = best_ps_sheet {
                let blk_bboxes = compute_block_bboxes(doc, layer_states);
                let mut m_boxes: Vec<(f64, f64, f64, f64)> = Vec::new();
                for &e in &cached_ents[mi].2 {
                    if !entity_is_visible(e, layer_states) {
                        continue;
                    }
                    if let Some(b) = entity_bbox_rotated(doc, e, &blk_bboxes, 1.0, 0.0, false) {
                        m_boxes.push(b);
                    }
                }
                if let Some(m_bb) = compute_smart_bbox_rs(&m_boxes) {
                    let w = m_bb.width.abs();
                    let h = m_bb.height.abs();
                    if w > 1e-6 && h > 1e-6 {
                        let ar = (w / h).max(h / w);
                        if ar > 3.5 {
                            let (n, bh, ents, _, _) = cached_ents.swap_remove(ps_i);
                            return Ok((n, bh, ents, summaries));
                        }
                    }
                }
            }
        }
        let (n, h, ents, _, _) = cached_ents.swap_remove(mi);
        return Ok((n, h, ents, summaries));
    }

    if let Some((n, h, ents, _, _)) = cached_ents.into_iter().next() {
        return Ok((n, h, ents, summaries));
    }
    Err("No layouts found in CAD document".to_string())
}

pub fn detect_ucs_deg(
    doc: &CadDocument,
    layout_name: &str,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
) -> f64 {
    if !layout_name.eq_ignore_ascii_case("Model") {
        return 0.0;
    }
    let ux = doc.header.model_space_ucs_x_axis;
    let ang = ux.y.atan2(ux.x).to_degrees().rem_euclid(360.0);
    if !(1.0..=359.0).contains(&ang) {
        return 0.0;
    }
    fn collect_text_rots(
        doc: &CadDocument,
        e: &EntityType,
        layer_states: &HashMap<String, LayerState>,
        parent_rot_rad: f64,
        depth: usize,
        stack: &mut Vec<String>,
        vis_rots: &mut Vec<f64>,
    ) {
        if depth > MAX_BLOCK_DEPTH || vis_rots.len() >= 2048 || !entity_is_visible(e, layer_states) {
            return;
        }
        match e {
            EntityType::Text(t) => {
                vis_rots.push((t.rotation + parent_rot_rad).to_degrees().rem_euclid(360.0).round());
            }
            EntityType::MText(m) => {
                vis_rots.push((m.rotation + parent_rot_rad).to_degrees().rem_euclid(360.0).round());
            }
            EntityType::AttributeEntity(a) if !a.flags.invisible => {
                vis_rots.push((a.rotation + parent_rot_rad).to_degrees().rem_euclid(360.0).round());
            }
            EntityType::Insert(ins) => {
                let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                let eff_rot = parent_rot_rad + mir * ins.rotation;
                for att in &ins.attributes {
                    if !att.flags.invisible {
                        vis_rots.push((att.rotation + parent_rot_rad).to_degrees().rem_euclid(360.0).round());
                    }
                }
                if check_block_expand(depth, &ins.block_name, stack) == BlockExpandGuard::Allow {
                    if let Some(br) = doc.block_records.get(&ins.block_name) {
                        stack.push(ins.block_name.clone());
                        for &h in &br.entity_handles {
                            if vis_rots.len() >= 2048 {
                                break;
                            }
                            if let Some(be) = doc.get_entity(h) {
                                collect_text_rots(
                                    doc,
                                    be,
                                    layer_states,
                                    eff_rot,
                                    depth + 1,
                                    stack,
                                    vis_rots,
                                );
                            }
                        }
                        stack.pop();
                    }
                }
            }
            _ => {}
        }
    }
    let mut vis_rots = Vec::new();
    let mut stack = Vec::with_capacity(MAX_BLOCK_DEPTH + 2);
    for e in ents {
        collect_text_rots(doc, e, layer_states, 0.0, 0, &mut stack, &mut vis_rots);
        if vis_rots.len() >= 2048 {
            break;
        }
    }
    if vis_rots.is_empty() {
        return 0.0;
    }
    let near_ucs = vis_rots
        .iter()
        .filter(|&&r| (r - ang).abs().min(360.0 - (r - ang).abs()) <= 5.0)
        .count();
    let near_zero = vis_rots
        .iter()
        .filter(|&&r| r.min(360.0 - r) <= 5.0)
        .count();
    let thresh = ((vis_rots.len() as f64) * 0.45) as usize;
    if near_ucs >= thresh.max(3) && near_ucs > near_zero {
        (ang * 100.0).round() / 100.0
    } else {
        0.0
    }
}

// ---------------------------------------------------------------------------
// Block local bboxes & exact 2D entity bbox
// ---------------------------------------------------------------------------
pub(crate) fn is_finite_box(b: (f64, f64, f64, f64)) -> bool {
    coord_is_valid(b.0)
        && coord_is_valid(b.1)
        && coord_is_valid(b.2)
        && coord_is_valid(b.3)
        && b.0 <= b.2
        && b.1 <= b.3
}

fn aabb_of_4(pts: &[(f64, f64); 4]) -> Option<(f64, f64, f64, f64)> {
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    for &(x, y) in pts {
        xmin = xmin.min(x);
        ymin = ymin.min(y);
        xmax = xmax.max(x);
        ymax = ymax.max(y);
    }
    let b = (xmin, ymin, xmax, ymax);
    if is_finite_box(b) { Some(b) } else { None }
}

pub(crate) fn text_visual_corners_2d(t: &acadrust::entities::Text) -> Option<[(f64, f64); 4]> {
    let txt = decode_cad_text_rs(&t.value);
    let trimmed = txt.trim();
    if trimmed.is_empty() {
        return None;
    }
    let h = t.height.abs().max(1e-4);
    let est_w = estimate_cad_text_width(trimmed, h, t.width_factor).max(h * 0.25);
    let v_align_default = match t.vertical_alignment {
        TextVerticalAlignment::Top => 1.0,
        TextVerticalAlignment::Middle => 0.5,
        _ => 0.0,
    };
    let (align_x, align_y, anchor, w) = match t.horizontal_alignment {
        TextHorizontalAlignment::Center => (
            0.5,
            v_align_default,
            t.alignment_point.unwrap_or(t.insertion_point),
            est_w,
        ),
        TextHorizontalAlignment::Middle => (
            0.5,
            0.5,
            t.alignment_point.unwrap_or(t.insertion_point),
            est_w,
        ),
        TextHorizontalAlignment::Right => (
            1.0,
            v_align_default,
            t.alignment_point.unwrap_or(t.insertion_point),
            est_w,
        ),
        TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => {
            let p0 = t.insertion_point;
            let p1 = t.alignment_point.unwrap_or(p0);
            let span = (p1.x - p0.x).hypot(p1.y - p0.y);
            (0.0, v_align_default, p0, if span > 1e-3 { span } else { est_w })
        }
        _ => {
            let pt = if matches!(
                t.vertical_alignment,
                TextVerticalAlignment::Top | TextVerticalAlignment::Middle
            ) {
                t.alignment_point.unwrap_or(t.insertion_point)
            } else {
                t.insertion_point
            };
            (0.0, v_align_default, pt, est_w)
        }
    };
    let (ox, oy) = ocs_to_wcs_xy(t.normal, anchor.x, anchor.y, anchor.z);
    let lx0 = -align_x * w;
    let lx1 = (1.0 - align_x) * w;
    let ly0 = -align_y * h;
    let ly1 = (1.0 - align_y) * h;
    let cr = t.rotation.cos();
    let sr = t.rotation.sin();
    Some([
        (ox + lx0 * cr - ly0 * sr, oy + lx0 * sr + ly0 * cr),
        (ox + lx1 * cr - ly0 * sr, oy + lx1 * sr + ly0 * cr),
        (ox + lx1 * cr - ly1 * sr, oy + lx1 * sr + ly1 * cr),
        (ox + lx0 * cr - ly1 * sr, oy + lx0 * sr + ly1 * cr),
    ])
}

pub(crate) fn mtext_visual_corners_2d(m: &acadrust::entities::MText) -> Option<[(f64, f64); 4]> {
    let txt = strip_mtext_formatting(&m.value);
    let trimmed = txt.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base_h = m.height.abs().max(1e-4);
    let (raw_h, eff_wf) = parse_mtext_leading_hw(&m.value, base_h, 0.85);
    let h = raw_h.abs().max(1e-4);
    let (align_x, align_y) = match m.attachment_point {
        AttachmentPoint::TopLeft => (0.0, 1.0),
        AttachmentPoint::TopCenter => (0.5, 1.0),
        AttachmentPoint::TopRight => (1.0, 1.0),
        AttachmentPoint::MiddleLeft => (0.0, 0.5),
        AttachmentPoint::MiddleCenter => (0.5, 0.5),
        AttachmentPoint::MiddleRight => (1.0, 0.5),
        AttachmentPoint::BottomLeft => (0.0, 0.0),
        AttachmentPoint::BottomCenter => (0.5, 0.0),
        AttachmentPoint::BottomRight => (1.0, 0.0),
    };
    let raw_w = estimate_cad_text_width(trimmed, h, eff_wf).max(h * 0.25);
    let vis_w = if m.rectangle_width.is_finite() && m.rectangle_width > h * 0.5 {
        raw_w.min(m.rectangle_width)
    } else {
        raw_w
    };
    let n_lines = if m.rectangle_width.is_finite() && m.rectangle_width > h * 0.5 {
        ((raw_w / m.rectangle_width).ceil() as usize).max(trimmed.lines().count().max(1))
    } else {
        trimmed.lines().count().max(1)
    };
    let total_h = (n_lines as f64) * h * 1.25;
    let lx0 = -align_x * vis_w;
    let lx1 = (1.0 - align_x) * vis_w;
    let ly0 = -align_y * total_h;
    let ly1 = (1.0 - align_y) * total_h;
    let cr = m.rotation.cos();
    let sr = m.rotation.sin();
    let ox = m.insertion_point.x;
    let oy = m.insertion_point.y;
    Some([
        (ox + lx0 * cr - ly0 * sr, oy + lx0 * sr + ly0 * cr),
        (ox + lx1 * cr - ly0 * sr, oy + lx1 * sr + ly0 * cr),
        (ox + lx1 * cr - ly1 * sr, oy + lx1 * sr + ly1 * cr),
        (ox + lx0 * cr - ly1 * sr, oy + lx0 * sr + ly1 * cr),
    ])
}

pub(crate) fn attrib_visual_corners_2d(
    att: &acadrust::entities::AttributeEntity,
) -> Option<[(f64, f64); 4]> {
    if att.flags.invisible {
        return None;
    }
    let txt = decode_cad_text_rs(&att.value);
    let trimmed = txt.trim();
    if trimmed.is_empty() {
        return None;
    }
    let h = att.height.abs().max(1e-4);
    let w = estimate_cad_text_width(trimmed, h, att.width_factor).max(h * 0.25);
    let use_align = (att.horizontal_alignment != acadrust::entities::HorizontalAlignment::Left
        || att.vertical_alignment != acadrust::entities::VerticalAlignment::Baseline)
        && (att.alignment_point.x.abs() > 1e-6 || att.alignment_point.y.abs() > 1e-6);
    let pt = if use_align {
        att.alignment_point
    } else {
        att.insertion_point
    };
    let align_x = match att.horizontal_alignment {
        acadrust::entities::HorizontalAlignment::Center
        | acadrust::entities::HorizontalAlignment::Middle => 0.5,
        acadrust::entities::HorizontalAlignment::Right => 1.0,
        _ => 0.0,
    };
    let align_y = match att.vertical_alignment {
        acadrust::entities::VerticalAlignment::Top => 1.0,
        acadrust::entities::VerticalAlignment::Middle => 0.5,
        _ => 0.0,
    };
    let (ox, oy) = ocs_to_wcs_xy(att.normal, pt.x, pt.y, pt.z);
    let lx0 = -align_x * w;
    let lx1 = (1.0 - align_x) * w;
    let ly0 = -align_y * h;
    let ly1 = (1.0 - align_y) * h;
    let cr = att.rotation.cos();
    let sr = att.rotation.sin();
    Some([
        (ox + lx0 * cr - ly0 * sr, oy + lx0 * sr + ly0 * cr),
        (ox + lx1 * cr - ly0 * sr, oy + lx1 * sr + ly0 * cr),
        (ox + lx1 * cr - ly1 * sr, oy + lx1 * sr + ly1 * cr),
        (ox + lx0 * cr - ly1 * sr, oy + lx0 * sr + ly1 * cr),
    ])
}

fn ellipse_sample_points_2d(el: &acadrust::entities::Ellipse) -> Vec<(f64, f64)> {
    let a_len = el.major_axis.x.hypot(el.major_axis.y);
    if !a_len.is_finite() || a_len < 1e-12 || !el.minor_axis_ratio.is_finite() {
        return Vec::new();
    }
    let b_len = a_len * el.minor_axis_ratio.abs();
    let rot = el.major_axis.y.atan2(el.major_axis.x);
    let (cr, sr) = (rot.cos(), rot.sin());
    let mut sweep = el.end_parameter - el.start_parameter;
    if !sweep.is_finite() {
        return Vec::new();
    }
    if sweep <= 1e-9 {
        sweep += std::f64::consts::TAU;
    }
    let closed = (sweep - std::f64::consts::TAU).abs() < 1e-4;
    let steps = ((sweep / (std::f64::consts::PI / 24.0)).ceil() as usize).clamp(12, 64);
    let limit_s = if closed { steps } else { steps + 1 };
    let sign = if el.normal.z < 0.0 { -1.0 } else { 1.0 };
    let mut pts = Vec::with_capacity(limit_s);
    for s in 0..limit_s {
        let t = el.start_parameter + sweep * (s as f64) / (steps as f64);
        let lx = a_len * t.cos();
        let ly = sign * b_len * t.sin();
        let ox = el.center.x + lx * cr - ly * sr;
        let oy = el.center.y + lx * sr + ly * cr;
        if ox.is_finite() && oy.is_finite() {
            pts.push((ox, oy));
        }
    }
    pts
}

fn entity_raw_bbox_2d(e: &EntityType) -> Option<(f64, f64, f64, f64)> {
    match e {
        EntityType::Ray(_)
        | EntityType::XLine(_)
        | EntityType::Viewport(_)
        | EntityType::AttributeDefinition(_) => return None,
        EntityType::Point(p) => {
            let b = (p.location.x, p.location.y, p.location.x, p.location.y);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Text(t) => return text_visual_corners_2d(t).and_then(|pts| aabb_of_4(&pts)),
        EntityType::MText(m) => return mtext_visual_corners_2d(m).and_then(|pts| aabb_of_4(&pts)),
        EntityType::Circle(c) => {
            let r = c.radius.abs();
            if !r.is_finite() || r <= 1e-12 {
                return None;
            }
            if c.normal.x.abs() < 1e-6 && c.normal.y.abs() < 1e-6 {
                let (cx, cy) = ocs_xy(c.normal.z, c.center.x, c.center.y);
                let b = (cx - r, cy - r, cx + r, cy + r);
                return if is_finite_box(b) { Some(b) } else { None };
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for k in 0..32 {
                let ang = std::f64::consts::TAU * (k as f64) / 32.0;
                let (wx, wy) = ocs_to_wcs_xy(
                    c.normal,
                    c.center.x + r * ang.cos(),
                    c.center.y + r * ang.sin(),
                    c.center.z,
                );
                xmin = xmin.min(wx);
                ymin = ymin.min(wy);
                xmax = xmax.max(wx);
                ymax = ymax.max(wy);
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Arc(a) => {
            let r = a.radius.abs();
            if !r.is_finite() || r <= 1e-12 {
                return None;
            }
            let mut sweep = (a.end_angle - a.start_angle).rem_euclid(std::f64::consts::TAU);
            if sweep < 1e-9 {
                sweep = std::f64::consts::TAU;
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            let mut acc = |(x, y): (f64, f64)| {
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
            };
            if a.normal.x.abs() < 1e-6 && a.normal.y.abs() < 1e-6 {
                let (cx, cy) = ocs_xy(a.normal.z, a.center.x, a.center.y);
                let mirror = a.normal.z < -0.999;
                let pt_at = |ang: f64| -> (f64, f64) {
                    let dx = r * ang.cos();
                    let dy = r * ang.sin();
                    (cx + if mirror { -dx } else { dx }, cy + dy)
                };
                acc(pt_at(a.start_angle));
                acc(pt_at(a.start_angle + sweep));
                let sa = a.start_angle.rem_euclid(std::f64::consts::TAU);
                for k in 0..4 {
                    let card = (k as f64) * std::f64::consts::FRAC_PI_2;
                    let diff = (card - sa).rem_euclid(std::f64::consts::TAU);
                    if diff <= sweep + 1e-9 {
                        acc(pt_at(card));
                    }
                }
            } else {
                let steps = ((sweep * 8.0).ceil() as usize).clamp(8, 32);
                for s in 0..=steps {
                    let ang = a.start_angle + sweep * (s as f64) / (steps as f64);
                    acc(ocs_to_wcs_xy(
                        a.normal,
                        a.center.x + r * ang.cos(),
                        a.center.y + r * ang.sin(),
                        a.center.z,
                    ));
                }
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Ellipse(el) => {
            let pts = ellipse_sample_points_2d(el);
            if pts.is_empty() {
                return None;
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (x, y) in pts {
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Insert(ins) => {
            let (x, y) = ocs_to_wcs_xy(ins.normal, ins.insert_point.x, ins.insert_point.y, ins.insert_point.z);
            let b = (x, y, x, y);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Wipeout(w) => {
            let verts = w.world_boundary_vertices();
            if verts.len() >= 3 {
                let mut xmin = f64::INFINITY;
                let mut ymin = f64::INFINITY;
                let mut xmax = f64::NEG_INFINITY;
                let mut ymax = f64::NEG_INFINITY;
                for v in &verts {
                    xmin = xmin.min(v.x);
                    ymin = ymin.min(v.y);
                    xmax = xmax.max(v.x);
                    ymax = ymax.max(v.y);
                }
                let b = (xmin, ymin, xmax, ymax);
                return if is_finite_box(b) { Some(b) } else { None };
            }
            return None;
        }
        EntityType::Tolerance(tol) => {
            let b = (
                tol.insertion_point.x,
                tol.insertion_point.y,
                tol.insertion_point.x,
                tol.insertion_point.y,
            );
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::AttributeEntity(att) => {
            return attrib_visual_corners_2d(att).and_then(|pts| aabb_of_4(&pts));
        }
        EntityType::LwPolyline(lp) => {
            let n = lp.vertices.len();
            if n == 0 {
                return None;
            }
            let mut local: Vec<(f64, f64)> = Vec::with_capacity(n + 8);
            local.push((lp.vertices[0].location.x, lp.vertices[0].location.y));
            let segs = if lp.is_closed { n } else { n.saturating_sub(1) };
            for i in 0..segs {
                let v0 = &lp.vertices[i];
                let v1 = &lp.vertices[(i + 1) % n];
                push_ocs_bulge_segment(
                    &mut local,
                    (v0.location.x, v0.location.y),
                    (v1.location.x, v1.location.y),
                    v0.bulge,
                );
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (lx, ly) in local {
                let (x, y) = ocs_to_wcs_xy(lp.normal, lx, ly, lp.elevation);
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Polyline2D(p) => {
            let n = p.vertices.len();
            if n == 0 {
                return None;
            }
            let mut local: Vec<(f64, f64)> = Vec::with_capacity(n + 8);
            local.push((p.vertices[0].location.x, p.vertices[0].location.y));
            let segs = if p.flags.is_closed() { n } else { n.saturating_sub(1) };
            for i in 0..segs {
                let v0 = &p.vertices[i];
                let v1 = &p.vertices[(i + 1) % n];
                push_ocs_bulge_segment(
                    &mut local,
                    (v0.location.x, v0.location.y),
                    (v1.location.x, v1.location.y),
                    v0.bulge,
                );
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (lx, ly) in local {
                let (x, y) = ocs_to_wcs_xy(p.normal, lx, ly, p.elevation);
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Hatch(h) => {
            let pts = hatch_boundary_points_2d(h);
            if pts.is_empty() {
                return None;
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (x, y) in pts {
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Spline(sp) => {
            let pts = eval_spline_2d(sp);
            if pts.is_empty() {
                return None;
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (x, y) in pts {
                if x.is_finite() && y.is_finite() {
                    xmin = xmin.min(x);
                    ymin = ymin.min(y);
                    xmax = xmax.max(x);
                    ymax = ymax.max(y);
                }
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Solid3D(_)
        | EntityType::Region(_)
        | EntityType::Surface(_)
        | EntityType::Body(_)
        | EntityType::MLine(_) => {
            let exploded = crate::rich_ir::explode_bridge::explode_acis_or_mline(e);
            if exploded.is_empty() {
                return None;
            }
            let cam = crate::rich_ir::explode_bridge::OrthoCamera3D::top_down();
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            let mut any = false;
            for sub in &exploded {
                for (pts2d, _) in crate::rich_ir::explode_bridge::project_exploded_entity_2d(sub, &cam) {
                    for p in pts2d {
                        if p[0].is_finite() && p[1].is_finite() {
                            xmin = xmin.min(p[0]);
                            ymin = ymin.min(p[1]);
                            xmax = xmax.max(p[0]);
                            ymax = ymax.max(p[1]);
                            any = true;
                        }
                    }
                }
            }
            let b = (xmin, ymin, xmax, ymax);
            return if any && is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Unknown(_) | EntityType::Extended(_) => {
            if let Some(dec) = crate::protocol::decode_single_tarch_dxf_entity(e) {
                if let Some(b) = dec.bbox_2d() {
                    if is_finite_box(b) {
                        return Some(b);
                    }
                }
            }
            if let Some(pf) = crate::fidelity_ext::extract_proxy_fallback(e) {
                if !pf.is_placeholder {
                    if let Some(((x0, y0), (x1, y1))) = pf.bounds {
                        let b = (x0, y0, x1, y1);
                        let is_zero = x0.abs() < 1e-12
                            && y0.abs() < 1e-12
                            && x1.abs() < 1e-12
                            && y1.abs() < 1e-12;
                        if !is_zero && is_finite_box(b) {
                            return Some(b);
                        }
                    }
                }
            }
            return None;
        }
        _ => {}
    }
    let bb = e.bounding_box();
    let is_zero = bb.min.x.abs() < 1e-12
        && bb.min.y.abs() < 1e-12
        && bb.max.x.abs() < 1e-12
        && bb.max.y.abs() < 1e-12;
    if is_zero {
        return None;
    }
    let b = (bb.min.x, bb.min.y, bb.max.x, bb.max.y);
    if is_finite_box(b) {
        Some(b)
    } else {
        None
    }
}

pub(crate) fn dimension_bbox_points_2d(
    doc: &CadDocument,
    dim_ent: &EntityType,
    d: &acadrust::entities::Dimension,
) -> Vec<(f64, f64)> {
    let base = d.base();
    let (tx, ty) = ocs_xy(base.normal.z, base.text_middle_point.x, base.text_middle_point.y);
    let mut pts = Vec::with_capacity(16);
    if coord_is_valid(tx) && coord_is_valid(ty) {
        pts.push((tx, ty));
    }
    let dx = base.definition_point.x;
    let dy = base.definition_point.y;
    let def_is_origin_sentinel = dx.abs() <= 1e-6
        && dy.abs() <= 1e-6
        && (tx.abs() > 1e-3 || ty.abs() > 1e-3);
    if !def_is_origin_sentinel && coord_is_valid(dx) && coord_is_valid(dy) {
        pts.push((dx, dy));
    }
    if crate::rich_ir::explode_bridge::is_blockless_dimension(doc, dim_ent) {
        for sub in crate::rich_ir::explode_bridge::explode_blockless_dimension(doc, dim_ent) {
            match sub {
                EntityType::Line(ln) => {
                    if coord_is_valid(ln.start.x) && coord_is_valid(ln.start.y) {
                        pts.push((ln.start.x, ln.start.y));
                    }
                    if coord_is_valid(ln.end.x) && coord_is_valid(ln.end.y) {
                        pts.push((ln.end.x, ln.end.y));
                    }
                }
                EntityType::Solid(so) => {
                    for v in [
                        so.first_corner,
                        so.second_corner,
                        so.third_corner,
                        so.fourth_corner,
                    ] {
                        if coord_is_valid(v.x) && coord_is_valid(v.y) {
                            pts.push((v.x, v.y));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    pts
}

fn transform_insert_local_box_rotated(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    blk_box: Option<(f64, f64, f64, f64)>,
    xclip_map: Option<&XClipMap>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
) -> Option<(f64, f64, f64, f64)> {
    if !do_rot {
        return transform_insert_local_box(doc, ins, blk_box, xclip_map);
    }
    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
    let sx = mir * ins.x_scale();
    let sy = ins.y_scale();
    let eff_rot = mir * ins.rotation;
    let cr = eff_rot.cos();
    let sr = eff_rot.sin();
    let (ix, iy) = ocs_to_wcs_xy(ins.normal, ins.insert_point.x, ins.insert_point.y, ins.insert_point.z);
    let cols = ins.column_count.max(1).min(200) as usize;
    let rows = ins.row_count.max(1).min(200) as usize;
    let col_idxs: &[usize] = if cols > 1 { &[0, cols - 1] } else { &[0] };
    let row_idxs: &[usize] = if rows > 1 { &[0, rows - 1] } else { &[0] };

    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut any = false;

    if let Some((bx0, by0, bx1, by1)) = blk_box {
        let (bpx, bpy) = doc
            .block_records
            .get(&ins.block_name)
            .map(|br| (br.base_point.x, br.base_point.y))
            .unwrap_or((0.0, 0.0));
        let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
        for &r in row_idxs {
            for &c in col_idxs {
                let gx = (c as f64) * ins.column_spacing;
                let gy = (r as f64) * ins.row_spacing;
                let ox = ix + gx * cr - gy * sr;
                let oy = iy + gx * sr + gy * cr;
                for &(lx, ly) in &corners {
                    let tx = (lx - bpx) * sx;
                    let ty = (ly - bpy) * sy;
                    let wx = ox + tx * cr - ty * sr;
                    let wy = oy + tx * sr + ty * cr;
                    let (rx, ry) = rot_xy(wx, wy, cos_a, sin_a);
                    if rx.is_finite() && ry.is_finite() {
                        xmin = xmin.min(rx);
                        ymin = ymin.min(ry);
                        xmax = xmax.max(rx);
                        ymax = ymax.max(ry);
                        any = true;
                    }
                }
            }
        }
    }

    if any {
        let xclip = match xclip_map {
            Some(xm) => resolve_insert_xclip_wcs_indexed(doc, xm, ins),
            None => resolve_insert_xclip_wcs(doc, ins),
        };
        if let Some((cx0, cy0, cx1, cy1)) = xclip {
            let mut rcx0 = f64::INFINITY;
            let mut rcy0 = f64::INFINITY;
            let mut rcx1 = f64::NEG_INFINITY;
            let mut rcy1 = f64::NEG_INFINITY;
            for (x, y) in [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)] {
                let (rx, ry) = rot_xy(x, y, cos_a, sin_a);
                rcx0 = rcx0.min(rx);
                rcy0 = rcy0.min(ry);
                rcx1 = rcx1.max(rx);
                rcy1 = rcy1.max(ry);
            }
            let ix0 = xmin.max(rcx0);
            let iy0 = ymin.max(rcy0);
            let ix1 = xmax.min(rcx1);
            let iy1 = ymax.min(rcy1);
            if ix1 >= ix0 && iy1 >= iy0 {
                xmin = ix0;
                ymin = iy0;
                xmax = ix1;
                ymax = iy1;
            } else {
                any = false;
                xmin = f64::INFINITY;
                ymin = f64::INFINITY;
                xmax = f64::NEG_INFINITY;
                ymax = f64::NEG_INFINITY;
            }
        }
    }

    for att in &ins.attributes {
        if let Some(pts) = attrib_visual_corners_2d(att) {
            for (ax, ay) in pts {
                let (rx, ry) = rot_xy(ax, ay, cos_a, sin_a);
                if rx.is_finite() && ry.is_finite() {
                    xmin = xmin.min(rx);
                    ymin = ymin.min(ry);
                    xmax = xmax.max(rx);
                    ymax = ymax.max(ry);
                    any = true;
                }
            }
        }
    }

    if any && is_finite_box((xmin, ymin, xmax, ymax)) {
        Some((xmin, ymin, xmax, ymax))
    } else {
        None
    }
}

fn transform_insert_local_box(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    blk_box: Option<(f64, f64, f64, f64)>,
    xclip_map: Option<&XClipMap>,
) -> Option<(f64, f64, f64, f64)> {
    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
    let sx = mir * ins.x_scale();
    let sy = ins.y_scale();
    let eff_rot = mir * ins.rotation;
    let cr = eff_rot.cos();
    let sr = eff_rot.sin();
    let (ix, iy) = ocs_to_wcs_xy(ins.normal, ins.insert_point.x, ins.insert_point.y, ins.insert_point.z);
    let cols = ins.column_count.max(1).min(200) as usize;
    let rows = ins.row_count.max(1).min(200) as usize;
    let col_idxs: &[usize] = if cols > 1 { &[0, cols - 1] } else { &[0] };
    let row_idxs: &[usize] = if rows > 1 { &[0, rows - 1] } else { &[0] };

    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut any = false;

    if let Some((bx0, by0, bx1, by1)) = blk_box {
        let (bpx, bpy) = doc
            .block_records
            .get(&ins.block_name)
            .map(|br| (br.base_point.x, br.base_point.y))
            .unwrap_or((0.0, 0.0));
        let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
        for &r in row_idxs {
            for &c in col_idxs {
                let gx = (c as f64) * ins.column_spacing;
                let gy = (r as f64) * ins.row_spacing;
                let ox = ix + gx * cr - gy * sr;
                let oy = iy + gx * sr + gy * cr;
                for &(lx, ly) in &corners {
                    let tx = (lx - bpx) * sx;
                    let ty = (ly - bpy) * sy;
                    let wx = ox + tx * cr - ty * sr;
                    let wy = oy + tx * sr + ty * cr;
                    if wx.is_finite() && wy.is_finite() {
                        xmin = xmin.min(wx);
                        ymin = ymin.min(wy);
                        xmax = xmax.max(wx);
                        ymax = ymax.max(wy);
                        any = true;
                    }
                }
            }
        }
    }

    if any {
        let xclip = match xclip_map {
            Some(xm) => resolve_insert_xclip_wcs_indexed(doc, xm, ins),
            None => resolve_insert_xclip_wcs(doc, ins),
        };
        if let Some((cx0, cy0, cx1, cy1)) = xclip {
            let ix0 = xmin.max(cx0);
            let iy0 = ymin.max(cy0);
            let ix1 = xmax.min(cx1);
            let iy1 = ymax.min(cy1);
            if ix1 >= ix0 && iy1 >= iy0 {
                xmin = ix0;
                ymin = iy0;
                xmax = ix1;
                ymax = iy1;
            } else {
                any = false;
                xmin = f64::INFINITY;
                ymin = f64::INFINITY;
                xmax = f64::NEG_INFINITY;
                ymax = f64::NEG_INFINITY;
            }
        }
    }

    for att in &ins.attributes {
        if let Some(pts) = attrib_visual_corners_2d(att) {
            if let Some((ax0, ay0, ax1, ay1)) = aabb_of_4(&pts) {
                xmin = xmin.min(ax0);
                ymin = ymin.min(ay0);
                xmax = xmax.max(ax1);
                ymax = ymax.max(ay1);
                any = true;
            }
        }
    }

    if any && is_finite_box((xmin, ymin, xmax, ymax)) {
        Some((xmin, ymin, xmax, ymax))
    } else {
        None
    }
}

fn compute_block_bbox_rec(
    doc: &CadDocument,
    block_name: &str,
    layer_states: &HashMap<String, LayerState>,
    xclip_map: Option<&XClipMap>,
    depth: usize,
    visiting: &mut HashSet<String>,
    memo: &mut HashMap<String, Option<(f64, f64, f64, f64)>>,
) -> Option<(f64, f64, f64, f64)> {
    if let Some(&cached) = memo.get(block_name) {
        return cached;
    }
    let visit_key = block_name.to_ascii_lowercase();
    if depth >= MAX_BLOCK_DEPTH || !visiting.insert(visit_key.clone()) {
        return None;
    }
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut count = 0usize;

    if let Some(br) = doc.block_records.get(block_name) {
        for h in &br.entity_handles {
            let Some(e) = doc.get_entity(*h) else {
                continue;
            };
            if !entity_is_visible(e, layer_states) {
                continue;
            }
            let bb_opt = match e {
                EntityType::Insert(sub) => {
                    let sub_blk_box = compute_block_bbox_rec(
                        doc,
                        &sub.block_name,
                        layer_states,
                        xclip_map,
                        depth + 1,
                        visiting,
                        memo,
                    );
                    transform_insert_local_box(doc, sub, sub_blk_box, xclip_map)
                }
                EntityType::AttributeDefinition(_) => None,
                EntityType::Dimension(d) => {
                    let pts = dimension_bbox_points_2d(doc, e, d);
                    if pts.is_empty() {
                        None
                    } else {
                        let mut x0 = f64::INFINITY;
                        let mut y0 = f64::INFINITY;
                        let mut x1 = f64::NEG_INFINITY;
                        let mut y1 = f64::NEG_INFINITY;
                        for (px, py) in pts {
                            x0 = x0.min(px);
                            y0 = y0.min(py);
                            x1 = x1.max(px);
                            y1 = y1.max(py);
                        }
                        if is_finite_box((x0, y0, x1, y1)) {
                            Some((x0, y0, x1, y1))
                        } else {
                            None
                        }
                    }
                }
                _ => entity_raw_bbox_2d(e),
            };
            if let Some((x0, y0, x1, y1)) = bb_opt {
                xmin = xmin.min(x0);
                ymin = ymin.min(y0);
                xmax = xmax.max(x1);
                ymax = ymax.max(y1);
                count += 1;
            }
        }
    }
    visiting.remove(&visit_key);
    let res = if count > 0 && is_finite_box((xmin, ymin, xmax, ymax)) {
        Some((xmin, ymin, xmax, ymax))
    } else {
        None
    };
    memo.insert(block_name.to_string(), res);
    res
}

pub(crate) fn compute_block_bboxes_with_xclip(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
    xclip_map: Option<&XClipMap>,
) -> HashMap<String, (f64, f64, f64, f64)> {
    let mut memo: HashMap<String, Option<(f64, f64, f64, f64)>> = HashMap::new();
    let mut visiting: HashSet<String> = HashSet::new();
    let mut out = HashMap::new();
    for br in doc.block_records.iter() {
        if br.name.starts_with("*Model_Space") || br.name.starts_with("*Paper_Space") {
            continue;
        }
        if let Some(bb) = compute_block_bbox_rec(
            doc,
            &br.name,
            layer_states,
            xclip_map,
            0,
            &mut visiting,
            &mut memo,
        ) {
            out.insert(br.name.clone(), bb);
        }
    }
    out
}

pub(crate) fn compute_block_bboxes(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
) -> HashMap<String, (f64, f64, f64, f64)> {
    let xclip_map = XClipMap::from_doc(doc);
    compute_block_bboxes_with_xclip(doc, layer_states, Some(&xclip_map))
}

#[derive(Clone, Default)]
pub struct XClipMap(pub HashMap<u64, bool>);

impl XClipMap {
    /// Build inverted-XClip lookup map in a single pass over `doc.objects.values()`.
    pub fn from_doc(doc: &CadDocument) -> Self {
        let mut inverted = HashMap::new();
        for obj in doc.objects.values() {
            if let ObjectType::Dictionary(d) = obj {
                if d.entries
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("ACAD_XREC_ROUNDTRIP"))
                {
                    inverted.insert(d.owner.value(), true);
                }
            }
        }
        Self(inverted)
    }
}

fn find_insert_spatial_filter<'a>(
    doc: &'a CadDocument,
    ins: &acadrust::entities::Insert,
) -> Option<&'a acadrust::objects::SpatialFilter> {
    let xdic_h = ins.common.xdictionary_handle?;
    let ObjectType::Dictionary(root_dic) = doc.objects.get(&xdic_h)? else {
        return None;
    };
    let filter_h = root_dic
        .entries
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("ACAD_FILTER"))
        .map(|(_, h)| *h)?;
    let ObjectType::Dictionary(filter_dic) = doc.objects.get(&filter_h)? else {
        return None;
    };
    let spatial_h = filter_dic
        .entries
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("SPATIAL"))
        .map(|(_, h)| *h)?;
    let ObjectType::SpatialFilter(sf) = doc.objects.get(&spatial_h)? else {
        return None;
    };
    if !sf.display_enabled || sf.boundary_points.len() < 2 {
        return None;
    }
    Some(sf)
}

fn transform_spatial_filter_wcs(
    sf: &acadrust::objects::SpatialFilter,
    ins: &acadrust::entities::Insert,
) -> Option<(f64, f64, f64, f64)> {
    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
    let sx = mir * ins.x_scale();
    let sy = ins.y_scale();
    let eff_rot = mir * ins.rotation;
    let cr = eff_rot.cos();
    let sr = eff_rot.sin();
    let (ix, iy) = (mir * ins.insert_point.x, ins.insert_point.y);
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    for pt in &sf.boundary_points {
        let tx = pt.x * sx;
        let ty = pt.y * sy;
        let wx = ix + tx * cr - ty * sr;
        let wy = iy + tx * sr + ty * cr;
        xmin = xmin.min(wx);
        ymin = ymin.min(wy);
        xmax = xmax.max(wx);
        ymax = ymax.max(wy);
    }
    if is_finite_box((xmin, ymin, xmax, ymax)) {
        Some((xmin, ymin, xmax, ymax))
    } else {
        None
    }
}

pub(crate) fn resolve_insert_xclip_wcs_indexed(
    doc: &CadDocument,
    xclip_map: &XClipMap,
    ins: &acadrust::entities::Insert,
) -> Option<(f64, f64, f64, f64)> {
    let sf = find_insert_spatial_filter(doc, ins)?;
    if xclip_map.0.get(&sf.handle.value()).copied().unwrap_or(false) {
        return None;
    }
    transform_spatial_filter_wcs(sf, ins)
}

pub(crate) fn resolve_insert_xclip_wcs(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
) -> Option<(f64, f64, f64, f64)> {
    let sf = find_insert_spatial_filter(doc, ins)?;
    let is_inverted = doc.objects.values().any(|obj| {
        if let ObjectType::Dictionary(d) = obj {
            d.owner == sf.handle
                && d.entries
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("ACAD_XREC_ROUNDTRIP"))
        } else {
            false
        }
    });
    if is_inverted {
        return None;
    }
    transform_spatial_filter_wcs(sf, ins)
}

fn expand_insert_boxes_rec(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    layer_states: &HashMap<String, LayerState>,
    parent_mat: [f64; 6], // [a, b, c, d, tx, ty]
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    depth: usize,
    stack: &mut Vec<String>,
    out: &mut Vec<(f64, f64, f64, f64)>,
) {
    if check_block_expand(depth, &ins.block_name, stack) != BlockExpandGuard::Allow {
        return;
    }
    let Some(br) = doc.block_records.get(&ins.block_name) else {
        return;
    };
    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
    let sx = mir * ins.x_scale();
    let sy = ins.y_scale();
    let eff_rot = mir * ins.rotation;
    let cr = eff_rot.cos();
    let sr = eff_rot.sin();
    let (ix, iy) = (mir * ins.insert_point.x, ins.insert_point.y);
    let bp = br.base_point;
    // Local block transform: p' = R(rot) * S(sx, sy) * (p - base_point) + (ix, iy)
    let la = cr * sx;
    let lb = -sr * sy;
    let lc = sr * sx;
    let ld = cr * sy;
    let ltx = ix - (la * bp.x + lb * bp.y);
    let lty = iy - (lc * bp.x + ld * bp.y);
    // Compose parent_mat * local_mat
    let [pa, pb, pc, pd, ptx, pty] = parent_mat;
    let cur = [
        pa * la + pb * lc,
        pa * lb + pb * ld,
        pc * la + pd * lc,
        pc * lb + pd * ld,
        pa * ltx + pb * lty + ptx,
        pc * ltx + pd * lty + pty,
    ];
    let xform = |lx: f64, ly: f64| -> (f64, f64) {
        let wx = cur[0] * lx + cur[1] * ly + cur[4];
        let wy = cur[2] * lx + cur[3] * ly + cur[5];
        if do_rot {
            rot_xy(wx, wy, cos_a, sin_a)
        } else {
            (wx, wy)
        }
    };
    stack.push(ins.block_name.clone());
    for h in &br.entity_handles {
        let Some(be) = doc.get_entity(*h) else {
            continue;
        };
        if !entity_is_visible(be, layer_states) {
            continue;
        }
        match be {
            EntityType::Insert(sub) => {
                expand_insert_boxes_rec(
                    doc,
                    sub,
                    layer_states,
                    cur,
                    cos_a,
                    sin_a,
                    do_rot,
                    depth + 1,
                    stack,
                    out,
                );
            }
            EntityType::AttributeDefinition(_) => {}
            _ => {
                let raw_bb = match be {
                    EntityType::Dimension(d) => {
                        let pts = dimension_bbox_points_2d(doc, be, d);
                        if pts.is_empty() {
                            None
                        } else {
                            let mut x0 = f64::INFINITY;
                            let mut y0 = f64::INFINITY;
                            let mut x1 = f64::NEG_INFINITY;
                            let mut y1 = f64::NEG_INFINITY;
                            for (px, py) in pts {
                                x0 = x0.min(px);
                                y0 = y0.min(py);
                                x1 = x1.max(px);
                                y1 = y1.max(py);
                            }
                            if is_finite_box((x0, y0, x1, y1)) {
                                Some((x0, y0, x1, y1))
                            } else {
                                None
                            }
                        }
                    }
                    _ => entity_raw_bbox_2d(be),
                };
                if let Some((bx0, by0, bx1, by1)) = raw_bb {
                    let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
                    let mut xmin = f64::INFINITY;
                    let mut ymin = f64::INFINITY;
                    let mut xmax = f64::NEG_INFINITY;
                    let mut ymax = f64::NEG_INFINITY;
                    for (cx, cy) in corners {
                        let (wx, wy) = xform(cx, cy);
                        xmin = xmin.min(wx);
                        ymin = ymin.min(wy);
                        xmax = xmax.max(wx);
                        ymax = ymax.max(wy);
                    }
                    if is_finite_box((xmin, ymin, xmax, ymax)) {
                        out.push((xmin, ymin, xmax, ymax));
                    }
                }
            }
        }
    }
    // Include visible attached ATTRIB entities (in parent_mat coordinate space, matching scene_ir)
    for att in &ins.attributes {
        if att.flags.invisible || att.common.invisible {
            continue;
        }
        let att_ly = if att.common.layer.is_empty() || att.common.layer == "0" {
            ins.common.layer.as_str()
        } else {
            att.common.layer.as_str()
        };
        if let Some(st) = layer_states.get(&att_ly.to_ascii_lowercase()) {
            if !st.visible {
                continue;
            }
        }
        if let Some(corners) = attrib_visual_corners_2d(att) {
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (cx, cy) in corners {
                let wx = pa * cx + pb * cy + ptx;
                let wy = pc * cx + pd * cy + pty;
                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                xmin = xmin.min(rx);
                ymin = ymin.min(ry);
                xmax = xmax.max(rx);
                ymax = ymax.max(ry);
            }
            if is_finite_box((xmin, ymin, xmax, ymax)) {
                out.push((xmin, ymin, xmax, ymax));
            }
        }
    }
    stack.pop();
}

pub(crate) fn expand_insert_boxes_for_smart_bbox(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    layer_states: &HashMap<String, LayerState>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    depth: usize,
    out: &mut Vec<(f64, f64, f64, f64)>,
) {
    let mut stack = Vec::new();
    expand_insert_boxes_rec(
        doc,
        ins,
        layer_states,
        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        cos_a,
        sin_a,
        do_rot,
        depth,
        &mut stack,
        out,
    );
}

pub(crate) fn entity_bbox_rotated(
    doc: &CadDocument,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
) -> Option<(f64, f64, f64, f64)> {
    entity_bbox_rotated_indexed(doc, e, blk_bboxes, None, cos_a, sin_a, do_rot)
}

pub(crate) fn entity_bbox_rotated_indexed(
    doc: &CadDocument,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    xclip_map: Option<&XClipMap>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
) -> Option<(f64, f64, f64, f64)> {
    let apply_r = |x: f64, y: f64| -> (f64, f64) {
        if do_rot {
            rot_xy(x, y, cos_a, sin_a)
        } else {
            (x, y)
        }
    };
    let box_of_pts = |pts: &[(f64, f64)]| -> Option<(f64, f64, f64, f64)> {
        if pts.is_empty() {
            return None;
        }
        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        for &(x, y) in pts {
            let (rx, ry) = apply_r(x, y);
            xmin = xmin.min(rx);
            ymin = ymin.min(ry);
            xmax = xmax.max(rx);
            ymax = ymax.max(ry);
        }
        let b = (xmin, ymin, xmax, ymax);
        if is_finite_box(b) { Some(b) } else { None }
    };

    match e {
        EntityType::Text(t) => {
            return text_visual_corners_2d(t).and_then(|pts| box_of_pts(&pts));
        }
        EntityType::MText(m) => {
            return mtext_visual_corners_2d(m).and_then(|pts| box_of_pts(&pts));
        }
        EntityType::Dimension(d) => {
            let pts = dimension_bbox_points_2d(doc, e, d);
            return box_of_pts(&pts);
        }
        EntityType::Insert(ins) => {
            let blk_box_opt = blk_bboxes.get(&ins.block_name).copied();
            return transform_insert_local_box_rotated(
                doc,
                ins,
                blk_box_opt,
                xclip_map,
                cos_a,
                sin_a,
                do_rot,
            );
        }
        EntityType::Line(l) if do_rot => {
            return box_of_pts(&[(l.start.x, l.start.y), (l.end.x, l.end.y)]);
        }
        EntityType::LwPolyline(lp) if do_rot => {
            let pts: Vec<(f64, f64)> = lp
                .vertices
                .iter()
                .map(|v| ocs_to_wcs_xy(lp.normal, v.location.x, v.location.y, lp.elevation))
                .collect();
            return box_of_pts(&pts);
        }
        EntityType::Polyline2D(p) if do_rot => {
            let pts: Vec<(f64, f64)> = p
                .vertices
                .iter()
                .map(|v| ocs_to_wcs_xy(p.normal, v.location.x, v.location.y, p.elevation))
                .collect();
            return box_of_pts(&pts);
        }
        EntityType::Polyline3D(p) if do_rot => {
            let pts: Vec<(f64, f64)> = p.vertices.iter().map(|v| (v.position.x, v.position.y)).collect();
            return box_of_pts(&pts);
        }
        EntityType::Polyline(p) if do_rot => {
            let pts: Vec<(f64, f64)> = p.vertices.iter().map(|v| (v.location.x, v.location.y)).collect();
            return box_of_pts(&pts);
        }
        EntityType::Circle(c) if do_rot => {
            if c.normal.x.abs() < 1e-6 && c.normal.y.abs() < 1e-6 {
                let (cx, cy) = ocs_xy(c.normal.z, c.center.x, c.center.y);
                let (rx, ry) = apply_r(cx, cy);
                let r = c.radius.abs();
                let b = (rx - r, ry - r, rx + r, ry + r);
                return if is_finite_box(b) { Some(b) } else { None };
            }
            let r = c.radius.abs();
            let mut pts = Vec::with_capacity(32);
            for k in 0..32 {
                let ang = std::f64::consts::TAU * (k as f64) / 32.0;
                pts.push(ocs_to_wcs_xy(
                    c.normal,
                    c.center.x + r * ang.cos(),
                    c.center.y + r * ang.sin(),
                    c.center.z,
                ));
            }
            return box_of_pts(&pts);
        }
        EntityType::Arc(a) if do_rot => {
            let r = a.radius.abs();
            let mut sweep = (a.end_angle - a.start_angle).rem_euclid(std::f64::consts::TAU);
            if sweep < 1e-9 {
                sweep = std::f64::consts::TAU;
            }
            let mut pts = Vec::with_capacity(9);
            for s in 0..=8 {
                let ang = a.start_angle + sweep * (s as f64) / 8.0;
                pts.push(ocs_to_wcs_xy(
                    a.normal,
                    a.center.x + r * ang.cos(),
                    a.center.y + r * ang.sin(),
                    a.center.z,
                ));
            }
            return box_of_pts(&pts);
        }
        EntityType::Ellipse(el) if do_rot => {
            let pts = ellipse_sample_points_2d(el);
            return box_of_pts(&pts);
        }
        EntityType::Hatch(h) if do_rot => {
            let pts = hatch_boundary_points_2d(h);
            return box_of_pts(&pts);
        }
        EntityType::Spline(sp) if do_rot => {
            let pts = eval_spline_2d(sp);
            return box_of_pts(&pts);
        }
        EntityType::Solid(s) if do_rot => {
            let pts = [
                ocs_to_wcs_xy(s.normal, s.first_corner.x, s.first_corner.y, s.first_corner.z),
                ocs_to_wcs_xy(s.normal, s.second_corner.x, s.second_corner.y, s.second_corner.z),
                ocs_to_wcs_xy(s.normal, s.third_corner.x, s.third_corner.y, s.third_corner.z),
                ocs_to_wcs_xy(s.normal, s.fourth_corner.x, s.fourth_corner.y, s.fourth_corner.z),
            ];
            return box_of_pts(&pts);
        }
        _ => {}
    }

    let raw = entity_raw_bbox_2d(e)?;
    if !do_rot {
        return Some(raw);
    }
    box_of_pts(&[(raw.0, raw.1), (raw.2, raw.1), (raw.2, raw.3), (raw.0, raw.3)])
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SmartBBoxResult {
    pub sheet: (f64, f64, f64, f64),
    pub extents: (f64, f64, f64, f64),
    pub outliers_excluded: usize,
}

pub(crate) fn compute_smart_bbox_rs(boxes: &[(f64, f64, f64, f64)]) -> Option<BBoxDict> {
    compute_smart_bbox_unrounded_rs(boxes)
        .map(|(xmin, ymin, xmax, ymax)| BBoxDict::from_bounds(xmin, ymin, xmax, ymax))
}

pub(crate) fn compute_smart_bbox_unrounded_rs(
    boxes: &[(f64, f64, f64, f64)],
) -> Option<(f64, f64, f64, f64)> {
    compute_smart_bbox_with_stats(boxes).map(|r| r.sheet)
}

pub(crate) fn compute_smart_bbox_with_stats(
    boxes: &[(f64, f64, f64, f64)],
) -> Option<SmartBBoxResult> {
    use rstar::primitives::{GeomWithData, Rectangle};
    use rstar::{RTree, AABB};

    if boxes.is_empty() {
        return None;
    }
    let mut raw_xmin = f64::INFINITY;
    let mut raw_ymin = f64::INFINITY;
    let mut raw_xmax = f64::NEG_INFINITY;
    let mut raw_ymax = f64::NEG_INFINITY;
    for &(x0, y0, x1, y1) in boxes {
        raw_xmin = raw_xmin.min(x0);
        raw_ymin = raw_ymin.min(y0);
        raw_xmax = raw_xmax.max(x1);
        raw_ymax = raw_ymax.max(y1);
    }
    let extents = (raw_xmin, raw_ymin, raw_xmax, raw_ymax);
    let n = boxes.len();
    if n < 3 {
        return Some(SmartBBoxResult {
            sheet: extents,
            extents,
            outliers_excluded: 0,
        });
    }

    let mut excluded_mask = vec![false; n];
    let mut fallback_main_bb = extents;

    if n >= 8 {
        // Rotation-invariant isolated far-outlier filter:
        // 1) Measure median entity diagonal span & dense P10..P90 core diagonal.
        // 2) Cluster entities into 2D connected components via R*-Tree.
        // 3) Reject ONLY tiny isolated dots/slivers (`diag < median_entity_span * 0.05`) that lie
        //    `> 8 * main_cluster_diag` outside the main cluster. Any continuous geometry or rotated
        //    frame border (even rotated 35 deg or spanning 85% blank space) is 100% preserved.
        let mut diags: Vec<f64> = Vec::with_capacity(n);
        let mut pts_x: Vec<f64> = Vec::with_capacity(n * 2);
        let mut pts_y: Vec<f64> = Vec::with_capacity(n * 2);
        for &(x0, y0, x1, y1) in boxes {
            let d = (x1 - x0).hypot(y1 - y0);
            if d.is_finite() && d > 1e-9 {
                diags.push(d);
            }
            pts_x.push(x0);
            pts_x.push(x1);
            pts_y.push(y0);
            pts_y.push(y1);
        }
        let median_entity_span = if diags.is_empty() {
            1e-6
        } else {
            diags.sort_by(|a, b| a.total_cmp(b));
            diags[diags.len() / 2]
        };

        pts_x.sort_by(|a, b| a.total_cmp(b));
        pts_y.sort_by(|a, b| a.total_cmp(b));
        let p25_x = pts_x[pts_x.len() / 4];
        let p75_x = pts_x[((pts_x.len() * 3) / 4).min(pts_x.len() - 1)];
        let p25_y = pts_y[pts_y.len() / 4];
        let p75_y = pts_y[((pts_y.len() * 3) / 4).min(pts_y.len() - 1)];
        let core_diag = (p75_x - p25_x).hypot(p75_y - p25_y).max(median_entity_span);

        let cluster_tol = (core_diag * 0.25).max(median_entity_span * 10.0).max(1e-6);
        let cell_sz = (cluster_tol * 0.25).max(1e-6);
        struct SeedAcc {
            count: usize,
            bb: (f64, f64, f64, f64),
        }
        let mut seed_map: HashMap<(u8, i64, i64, i64, i64), usize> = HashMap::new();
        let mut seeds: Vec<SeedAcc> = Vec::new();
        let mut box_to_seed: Vec<usize> = Vec::with_capacity(n);
        let q_cell = |v: f64| -> i64 { (v / cell_sz).floor().clamp(-1e12, 1e12) as i64 };
        for &(x0, y0, x1, y1) in boxes {
            let key = if (x1 - x0).max(y1 - y0) <= cell_sz {
                let cx = 0.5 * (x0 + x1);
                let cy = 0.5 * (y0 + y1);
                (0u8, q_cell(cx), q_cell(cy), 0i64, 0i64)
            } else {
                (1u8, q_cell(x0), q_cell(y0), q_cell(x1), q_cell(y1))
            };
            let sid = match seed_map.get(&key) {
                Some(&idx) => {
                    let s = &mut seeds[idx];
                    s.count += 1;
                    s.bb.0 = s.bb.0.min(x0);
                    s.bb.1 = s.bb.1.min(y0);
                    s.bb.2 = s.bb.2.max(x1);
                    s.bb.3 = s.bb.3.max(y1);
                    idx
                }
                None => {
                    let idx = seeds.len();
                    seed_map.insert(key, idx);
                    seeds.push(SeedAcc {
                        count: 1,
                        bb: (x0, y0, x1, y1),
                    });
                    idx
                }
            };
            box_to_seed.push(sid);
        }
        let m = seeds.len();
        let rt_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = seeds
            .iter()
            .enumerate()
            .map(|(i, s)| {
                GeomWithData::new(Rectangle::from_corners([s.bb.0, s.bb.1], [s.bb.2, s.bb.3]), i)
            })
            .collect();
        let rt = RTree::bulk_load(rt_items);
        let mut parent: Vec<usize> = (0..m).collect();
        fn uf_find(p: &mut [usize], mut x: usize) -> usize {
            while p[x] != x {
                p[x] = p[p[x]];
                x = p[x];
            }
            x
        }
        for (i, s) in seeds.iter().enumerate() {
            let (x0, y0, x1, y1) = s.bb;
            let env = AABB::from_corners(
                [x0 - cluster_tol, y0 - cluster_tol],
                [x1 + cluster_tol, y1 + cluster_tol],
            );
            for hit in rt.locate_in_envelope_intersecting(env) {
                let j = hit.data;
                if j > i {
                    let ri = uf_find(&mut parent, i);
                    let rj = uf_find(&mut parent, j);
                    if ri != rj {
                        parent[rj] = ri;
                    }
                }
            }
        }

        struct CompBox {
            count: usize,
            bb: (f64, f64, f64, f64),
        }
        let mut comps: HashMap<usize, CompBox> = HashMap::new();
        for (i, s) in seeds.iter().enumerate() {
            let root = uf_find(&mut parent, i);
            let ent = comps.entry(root).or_insert(CompBox {
                count: 0,
                bb: s.bb,
            });
            ent.count += s.count;
            ent.bb.0 = ent.bb.0.min(s.bb.0);
            ent.bb.1 = ent.bb.1.min(s.bb.1);
            ent.bb.2 = ent.bb.2.max(s.bb.2);
            ent.bb.3 = ent.bb.3.max(s.bb.3);
        }

        let (main_count, main_bb) = comps
            .values()
            .max_by(|a, b| {
                a.count.cmp(&b.count).then_with(|| {
                    let aa = (a.bb.2 - a.bb.0) * (a.bb.3 - a.bb.1);
                    let ba = (b.bb.2 - b.bb.0) * (b.bb.3 - b.bb.1);
                    aa.total_cmp(&ba)
                })
            })
            .map(|c| (c.count, c.bb))
            .unwrap_or((n, (p25_x, p25_y, p75_x, p75_y)));
        fallback_main_bb = main_bb;
        let main_cluster_diag = (main_bb.2 - main_bb.0)
            .hypot(main_bb.3 - main_bb.1)
            .max(core_diag)
            .max(1e-6);

        let rect_dist = |b: (f64, f64, f64, f64), m: (f64, f64, f64, f64)| -> f64 {
            let dx = (m.0 - b.2).max(0.0).max(b.0 - m.2);
            let dy = (m.1 - b.3).max(0.0).max(b.1 - m.3);
            dx.hypot(dy)
        };

        let tiny_diag_thresh = median_entity_span * 0.05;
        let far_dist_thresh = 8.0 * main_cluster_diag;
        let remote_island_thresh = 20.0 * main_cluster_diag;

        for (i, &(x0, y0, x1, y1)) in boxes.iter().enumerate() {
            let root = uf_find(&mut parent, box_to_seed[i]);
            let comp = &comps[&root];
            let d = (x1 - x0).hypot(y1 - y0);
            let is_tiny_far =
                d < tiny_diag_thresh && rect_dist((x0, y0, x1, y1), main_bb) > far_dist_thresh;
            let is_remote_stray_island = comp.count <= 2
                && comp.count * 8 <= main_count
                && rect_dist(comp.bb, main_bb) > remote_island_thresh;
            if is_tiny_far || is_remote_stray_island {
                excluded_mask[i] = true;
            }
        }
    }

    // Single-entity giant-blowup outlier guard (O(N), works even on small drawings with N >= 3,
    // e.g. a single giant_text_height=1e9 overlapping the origin). Only excludes a lone extreme
    // entity that inflates the sheet bbox area by >100x AND linear span by >10x.
    for _ in 0..4 {
        let mut active_cnt = 0usize;
        let mut min_x = (f64::INFINITY, usize::MAX);
        let mut min_x2 = f64::INFINITY;
        let mut min_y = (f64::INFINITY, usize::MAX);
        let mut min_y2 = f64::INFINITY;
        let mut max_x = (f64::NEG_INFINITY, usize::MAX);
        let mut max_x2 = f64::NEG_INFINITY;
        let mut max_y = (f64::NEG_INFINITY, usize::MAX);
        let mut max_y2 = f64::NEG_INFINITY;

        for (i, &(x0, y0, x1, y1)) in boxes.iter().enumerate() {
            if excluded_mask[i] {
                continue;
            }
            active_cnt += 1;
            if x0 < min_x.0 {
                min_x2 = min_x.0;
                min_x = (x0, i);
            } else if x0 < min_x2 {
                min_x2 = x0;
            }
            if y0 < min_y.0 {
                min_y2 = min_y.0;
                min_y = (y0, i);
            } else if y0 < min_y2 {
                min_y2 = y0;
            }
            if x1 > max_x.0 {
                max_x2 = max_x.0;
                max_x = (x1, i);
            } else if x1 > max_x2 {
                max_x2 = x1;
            }
            if y1 > max_y.0 {
                max_y2 = max_y.0;
                max_y = (y1, i);
            } else if y1 > max_y2 {
                max_y2 = y1;
            }
        }
        if active_cnt < 3 {
            break;
        }
        let full_w = (max_x.0 - min_x.0).max(0.0);
        let full_h = (max_y.0 - min_y.0).max(0.0);
        let full_diag = full_w.hypot(full_h);
        if !full_diag.is_finite() || full_diag <= 1e-6 {
            break;
        }
        let full_area =
            full_w.max(full_diag * 1e-3).max(1e-6) * full_h.max(full_diag * 1e-3).max(1e-6);

        let mut cands = [min_x.1, min_y.1, max_x.1, max_y.1];
        cands.sort_unstable();
        let mut worst: Option<(usize, f64)> = None;
        let mut prev_c = usize::MAX;
        for c in cands {
            if c == usize::MAX || c == prev_c {
                continue;
            }
            prev_c = c;
            let rx0 = if c == min_x.1 { min_x2 } else { min_x.0 };
            let ry0 = if c == min_y.1 { min_y2 } else { min_y.0 };
            let rx1 = if c == max_x.1 { max_x2 } else { max_x.0 };
            let ry1 = if c == max_y.1 { max_y2 } else { max_y.0 };
            if !(rx0.is_finite() && ry0.is_finite() && rx1.is_finite() && ry1.is_finite()) {
                continue;
            }
            let rw = (rx1 - rx0).max(0.0);
            let rh = (ry1 - ry0).max(0.0);
            let rdiag = rw.hypot(rh);
            if rdiag <= 1e-6 {
                continue;
            }
            let rarea = rw.max(rdiag * 1e-3).max(1e-6) * rh.max(rdiag * 1e-3).max(1e-6);
            let area_ratio = full_area / rarea;
            let diag_ratio = full_diag / rdiag;
            if area_ratio > 100.0 && diag_ratio > 10.0 {
                if worst.map(|(_, r)| area_ratio > r).unwrap_or(true) {
                    worst = Some((c, area_ratio));
                }
            }
        }
        if let Some((idx, _)) = worst {
            excluded_mask[idx] = true;
        } else {
            break;
        }
    }

    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut kept = 0usize;
    let mut excluded = 0usize;
    for (i, &(x0, y0, x1, y1)) in boxes.iter().enumerate() {
        if excluded_mask[i] {
            excluded += 1;
            continue;
        }
        xmin = xmin.min(x0);
        ymin = ymin.min(y0);
        xmax = xmax.max(x1);
        ymax = ymax.max(y1);
        kept += 1;
    }
    let sheet = if kept == 0 || (xmax - xmin) < 1e-9 || (ymax - ymin) < 1e-9 {
        fallback_main_bb
    } else {
        (xmin, ymin, xmax, ymax)
    };
    Some(SmartBBoxResult {
        sheet,
        extents,
        outliers_excluded: excluded,
    })
}

/// True Cox-de Boor rational/non-rational B-spline evaluator for DXF/DWG `SPLINE` entities.
pub fn eval_spline_2d(sp: &acadrust::entities::Spline) -> Vec<(f64, f64)> {
    let n = sp.control_points.len();
    let deg = (sp.degree.max(1) as usize).min(n.saturating_sub(1));
    let expected_knots = n + deg + 1;
    if n >= 2 && deg >= 1 && sp.knots.len() >= expected_knots {
        let t_min = sp.knots[deg];
        let t_max = sp.knots[n];
        if t_min.is_finite() && t_max.is_finite() && t_max > t_min + 1e-9 {
            let samples = (n * 8).clamp(16, 256);
            let has_weights = sp.weights.len() == n;
            let mut out = Vec::with_capacity(samples + 1);
            let mut basis = vec![0.0_f64; deg + 1];
            for s in 0..=samples {
                let mut u = t_min + (t_max - t_min) * (s as f64 / samples as f64);
                if s == samples {
                    u = t_max - 1e-12;
                }
                let mut k = deg;
                for i in deg..n {
                    if u >= sp.knots[i] && u < sp.knots[i + 1] {
                        k = i;
                        break;
                    }
                }
                if s == samples {
                    k = n - 1;
                }
                for b in &mut basis {
                    *b = 0.0;
                }
                basis[0] = 1.0;
                for j in 1..=deg {
                    let mut saved = 0.0;
                    for r in 0..j {
                        let left = u - sp.knots[k + 1 - j + r];
                        let right = sp.knots[k + 1 + r] - u;
                        let denom = right + left;
                        let term = if denom.abs() > 1e-12 {
                            basis[r] / denom
                        } else {
                            0.0
                        };
                        basis[r] = saved + right * term;
                        saved = left * term;
                    }
                    basis[j] = saved;
                }
                let mut x = 0.0;
                let mut y = 0.0;
                let mut w_sum = 0.0;
                for r in 0..=deg {
                    let ci = (k + r).saturating_sub(deg);
                    if ci < n {
                        let w = if has_weights {
                            sp.weights[ci].max(1e-6)
                        } else {
                            1.0
                        };
                        let bw = basis[r] * w;
                        x += bw * sp.control_points[ci].x;
                        y += bw * sp.control_points[ci].y;
                        w_sum += bw;
                    }
                }
                if w_sum > 1e-12 && x.is_finite() && y.is_finite() {
                    out.push((x / w_sum, y / w_sum));
                }
            }
            if out.len() >= 2 {
                return out;
            }
        }
    }
    let src = if !sp.fit_points.is_empty() {
        &sp.fit_points
    } else {
        &sp.control_points
    };
    src.iter().map(|p| (p.x, p.y)).collect()
}

// ---------------------------------------------------------------------------
// Serializable JSON outputs
// ---------------------------------------------------------------------------
#[derive(Debug, Serialize, Clone)]
pub struct BBoxDict {
    pub xmin: f64,
    pub ymin: f64,
    pub xmax: f64,
    pub ymax: f64,
    pub width: f64,
    pub height: f64,
}

impl BBoxDict {
    pub(crate) fn from_bounds(xmin: f64, ymin: f64, xmax: f64, ymax: f64) -> Self {
        let span = (xmax - xmin).abs().max((ymax - ymin).abs());
        let dec = (3.0 - span.max(1e-9).log10().floor()).clamp(2.0, 6.0) as i32;
        let factor = 10_f64.powi(dec);
        let r = |v: f64| (v * factor).round() / factor;
        Self {
            xmin: r(xmin),
            ymin: r(ymin),
            xmax: r(xmax),
            ymax: r(ymax),
            width: r(xmax - xmin),
            height: r(ymax - ymin),
        }
    }
}

pub(crate) fn round_bbox4_like_inspect(b: [f64; 4]) -> [f64; 4] {
    let bb = BBoxDict::from_bounds(b[0], b[1], b[2], b[3]);
    [bb.xmin, bb.ymin, bb.xmax, bb.ymax]
}

#[derive(Serialize, Clone)]
pub struct LayoutSummary {
    pub name: String,
    pub raw_name: String,
    pub entities: usize,
    pub annotations: usize,
}

#[derive(Serialize, Clone)]
pub struct TextItem {
    pub x: f64,
    pub y: f64,
    #[serde(skip)]
    pub cx: f64,
    #[serde(skip)]
    pub cy: f64,
    pub text: String,
    #[serde(rename = "type")]
    pub etype: String,
    pub layer: String,
    pub aci: u16,
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

#[derive(Serialize, Clone, Default)]
pub struct DimBoundTarget {
    pub anchor: &'static str,
    pub handle: String,
    pub etype: String,
    pub layer: String,
    pub match_kind: &'static str,
    pub dist: f64,
}

#[derive(Serialize, Clone, Default)]
pub struct DimItem {
    pub x: f64,
    pub y: f64,
    pub shown: String,
    #[serde(rename = "override")]
    pub override_txt: String,
    pub measured_cad: Option<f64>,
    pub layer: String,
    pub aci: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defpoint1: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defpoint2: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_line_point: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle_deg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimlfac: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_scale_linear: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bound_targets: Vec<DimBoundTarget>,
}

enum GeomAnchorShape {
    Point([f64; 2], &'static str),
    Segment([f64; 2], [f64; 2]),
}

struct GeomAnchorEntry {
    handle: String,
    etype: &'static str,
    layer: String,
    shape: GeomAnchorShape,
}

pub(crate) fn resolve_dimlfac_rs(doc: &CadDocument, d: &acadrust::entities::Dimension) -> Option<f64> {
    use acadrust::xdata::XDataValue;
    let base = d.base();
    if let Some(rec) = base
        .common
        .extended_data
        .records()
        .iter()
        .find(|r| r.application_name.eq_ignore_ascii_case("ACAD"))
    {
        let mut in_dstyle = false;
        let vals = &rec.values;
        for i in 0..vals.len() {
            if matches!(&vals[i], XDataValue::String(s) if s.eq_ignore_ascii_case("DSTYLE")) {
                in_dstyle = true;
                continue;
            }
            if in_dstyle {
                if let XDataValue::Integer16(144) = vals[i] {
                    if let Some(next) = vals.get(i + 1) {
                        let v = match next {
                            XDataValue::Real(f)
                            | XDataValue::Distance(f)
                            | XDataValue::ScaleFactor(f) => Some(*f),
                            _ => None,
                        };
                        if let Some(f) = v.filter(|x| x.is_finite() && *x > 0.0) {
                            return Some((f * 10_000.0).round() / 10_000.0);
                        }
                    }
                }
            }
        }
    }
    let f = doc
        .dim_styles
        .get(&base.style_name)
        .map(|s| s.dimlfac)
        .unwrap_or(doc.header.dim_linear_scale);
    if f.is_finite() && f > 0.0 {
        Some((f * 10_000.0).round() / 10_000.0)
    } else {
        None
    }
}

pub(crate) fn dim_calibration_ratio(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    scale_est: f64,
) -> Option<f64> {
    let base = d.base();
    if base.is_angular() {
        return None;
    }
    let ov = decode_cad_text_rs(&base.text).trim().to_string();
    let is_explicit_override = !ov.is_empty() && !ov.contains("<>");
    if is_explicit_override {
        return None;
    }
    let meas = d.measurement().abs() * scale_est.abs().max(1e-9);
    if !meas.is_finite() || meas <= 1e-6 {
        return None;
    }
    if !base.block_name.is_empty() {
        if let Some(dbr) = doc.block_records.get(&base.block_name) {
            for dh in &dbr.entity_handles {
                if let Some(de) = doc.get_entity(*dh) {
                    let s = match de {
                        EntityType::MText(m) => strip_mtext_formatting(&m.value),
                        EntityType::Text(t) => decode_cad_text_rs(&t.value).trim().to_string(),
                        _ => String::new(),
                    };
                    if !s.is_empty() {
                        if s.contains('°') || s.to_ascii_lowercase().contains("%%d") {
                            return None;
                        }
                        if let Some(v) = parse_first_positive_dim_number(&s) {
                            let r = v / meas;
                            if r.is_finite() && r > 1e-4 && r < 1e5 {
                                return Some(r);
                            }
                        }
                        break;
                    }
                }
            }
        }
    }
    resolve_dimlfac_rs(doc, d).filter(|&f| f.is_finite() && f > 1e-4 && f < 1e5)
}

fn build_dim_item_rs(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    parent_mat: [f64; 6],
    sc: f64,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    ly: String,
    aci: u16,
    handle: Option<String>,
) -> Option<DimItem> {
    use acadrust::entities::Dimension;
    let base = d.base();
    let ov = decode_cad_text_rs(&base.text).trim().to_string();
    let is_angular = base.is_angular();
    let meas = d.measurement() * if is_angular { 1.0 } else { sc };
    let meas_opt = if meas.is_finite() {
        Some((meas * 1000.0).round() / 1000.0)
    } else {
        None
    };
    let mut blk_shown = String::new();
    if !base.block_name.is_empty() {
        if let Some(dbr) = doc.block_records.get(&base.block_name) {
            for dh in &dbr.entity_handles {
                if let Some(de) = doc.get_entity(*dh) {
                    match de {
                        EntityType::MText(m) => {
                            let s = strip_mtext_formatting(&m.value);
                            if !s.is_empty() {
                                blk_shown = s;
                                break;
                            }
                        }
                        EntityType::Text(t) => {
                            let s = decode_cad_text_rs(&t.value).trim().to_string();
                            if !s.is_empty() {
                                blk_shown = s;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    let shown = if !blk_shown.is_empty() {
        blk_shown
    } else {
        format_dim_override_text(&ov, meas)
    };
    if shown.is_empty() {
        return None;
    }

    let xform_pt = |vx: f64, vy: f64| -> Option<[f64; 2]> {
        if !vx.is_finite() || !vy.is_finite() {
            return None;
        }
        let wx = parent_mat[0] * vx + parent_mat[1] * vy + parent_mat[4];
        let wy = parent_mat[2] * vx + parent_mat[3] * vy + parent_mat[5];
        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
        if rx.is_finite() && ry.is_finite() {
            Some([
                (rx * 10_000.0).round() / 10_000.0,
                (ry * 10_000.0).round() / 10_000.0,
            ])
        } else {
            None
        }
    };
    let xform_dir = |dx: f64, dy: f64| -> Option<[f64; 2]> {
        let wx = parent_mat[0] * dx + parent_mat[1] * dy;
        let wy = parent_mat[2] * dx + parent_mat[3] * dy;
        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
        let len = rx.hypot(ry);
        if len.is_finite() && len > 1e-12 {
            let ux = rx / len;
            let uy = ry / len;
            Some([
                (ux * 1_000_000.0).round() / 1_000_000.0,
                (uy * 1_000_000.0).round() / 1_000_000.0,
            ])
        } else {
            None
        }
    };

    let (dim_type, raw_p1, raw_p2, raw_lp, raw_dir, ang_deg) = match d {
        Dimension::Linear(dl) => {
            let (rx, ry) = (dl.rotation.cos(), dl.rotation.sin());
            let dir = xform_dir(rx, ry);
            let deg = dir.map(|[ux, uy]| {
                ((uy.atan2(ux).to_degrees().rem_euclid(360.0)) * 1000.0).round() / 1000.0
            });
            (
                "linear",
                Some((dl.first_point.x, dl.first_point.y)),
                Some((dl.second_point.x, dl.second_point.y)),
                Some((dl.definition_point.x, dl.definition_point.y)),
                dir,
                deg,
            )
        }
        Dimension::Aligned(da) => {
            let dir = xform_dir(
                da.second_point.x - da.first_point.x,
                da.second_point.y - da.first_point.y,
            );
            let deg = dir.map(|[ux, uy]| {
                ((uy.atan2(ux).to_degrees().rem_euclid(360.0)) * 1000.0).round() / 1000.0
            });
            (
                "aligned",
                Some((da.first_point.x, da.first_point.y)),
                Some((da.second_point.x, da.second_point.y)),
                Some((da.definition_point.x, da.definition_point.y)),
                dir,
                deg,
            )
        }
        Dimension::Radius(dr) => (
            "radius",
            Some((dr.angle_vertex.x, dr.angle_vertex.y)),
            Some((dr.definition_point.x, dr.definition_point.y)),
            Some((dr.definition_point.x, dr.definition_point.y)),
            xform_dir(
                dr.definition_point.x - dr.angle_vertex.x,
                dr.definition_point.y - dr.angle_vertex.y,
            ),
            None,
        ),
        Dimension::Diameter(dd) => (
            "diameter",
            Some((dd.angle_vertex.x, dd.angle_vertex.y)),
            Some((dd.definition_point.x, dd.definition_point.y)),
            Some((dd.definition_point.x, dd.definition_point.y)),
            xform_dir(
                dd.definition_point.x - dd.angle_vertex.x,
                dd.definition_point.y - dd.angle_vertex.y,
            ),
            None,
        ),
        Dimension::Angular2Ln(da2) => (
            "angular_2ln",
            Some((da2.first_point.x, da2.first_point.y)),
            Some((da2.second_point.x, da2.second_point.y)),
            Some((da2.dimension_arc.x, da2.dimension_arc.y)),
            None,
            Some(((d.measurement().to_degrees()) * 1000.0).round() / 1000.0),
        ),
        Dimension::Angular3Pt(da3) => (
            "angular_3pt",
            Some((da3.first_point.x, da3.first_point.y)),
            Some((da3.second_point.x, da3.second_point.y)),
            Some((da3.definition_point.x, da3.definition_point.y)),
            None,
            Some(((d.measurement().to_degrees()) * 1000.0).round() / 1000.0),
        ),
        Dimension::Ordinate(do_) => {
            let (x_ax, y_ax) = do_.local_axes();
            let ax = if do_.is_ordinate_type_x { x_ax } else { y_ax };
            (
                if do_.is_ordinate_type_x {
                    "ordinate_x"
                } else {
                    "ordinate_y"
                },
                Some((do_.feature_location.x, do_.feature_location.y)),
                Some((do_.leader_endpoint.x, do_.leader_endpoint.y)),
                Some((do_.leader_endpoint.x, do_.leader_endpoint.y)),
                xform_dir(ax.x, ax.y),
                None,
            )
        }
        Dimension::Arc(da) => (
            "arc",
            Some((da.first_extension_point.x, da.first_extension_point.y)),
            Some((da.second_extension_point.x, da.second_extension_point.y)),
            Some((da.definition_point.x, da.definition_point.y)),
            xform_dir(
                da.second_extension_point.x - da.first_extension_point.x,
                da.second_extension_point.y - da.first_extension_point.y,
            ),
            None,
        ),
        Dimension::LargeRadial(dlr) => (
            "large_radial",
            Some((dlr.override_center.x, dlr.override_center.y)),
            Some((dlr.chord_point.x, dlr.chord_point.y)),
            Some((dlr.definition_point.x, dlr.definition_point.y)),
            xform_dir(
                dlr.chord_point.x - dlr.override_center.x,
                dlr.chord_point.y - dlr.override_center.y,
            ),
            None,
        ),
    };

    let mp = xform_pt(base.text_middle_point.x, base.text_middle_point.y).unwrap_or([0.0, 0.0]);
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let resolved_dimlfac = if is_angular {
        None
    } else {
        resolve_dimlfac_rs(doc, d)
    };
    Some(DimItem {
        x: r2(mp[0]),
        y: r2(mp[1]),
        shown,
        override_txt: ov,
        measured_cad: meas_opt,
        layer: ly,
        aci,
        handle,
        dim_type: Some(dim_type.to_string()),
        defpoint1: raw_p1.and_then(|(vx, vy)| xform_pt(vx, vy)),
        defpoint2: raw_p2.and_then(|(vx, vy)| xform_pt(vx, vy)),
        dim_line_point: raw_lp.and_then(|(vx, vy)| xform_pt(vx, vy)),
        direction: raw_dir,
        angle_deg: ang_deg.filter(|v| v.is_finite()),
        dimlfac: resolved_dimlfac,
        dim_scale_linear: resolved_dimlfac,
        bound_targets: Vec::new(),
    })
}

fn push_geom_anchors_for_entity(
    e: &EntityType,
    handle: &str,
    layer: &str,
    mat: [f64; 6],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    out: &mut Vec<GeomAnchorEntry>,
) {
    const MAX_GEOM_ANCHORS: usize = 80_000;
    if out.len() >= MAX_GEOM_ANCHORS {
        return;
    }
    let xf = |x: f64, y: f64| -> Option<[f64; 2]> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let wx = mat[0] * x + mat[1] * y + mat[4];
        let wy = mat[2] * x + mat[3] * y + mat[5];
        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
        (rx.is_finite() && ry.is_finite()).then_some([rx, ry])
    };
    let mut push_poly_pts = |etype: &'static str, pts: &[[f64; 2]], closed: bool| {
        if pts.is_empty() || out.len() >= MAX_GEOM_ANCHORS {
            return;
        }
        for p in pts {
            if out.len() >= MAX_GEOM_ANCHORS {
                return;
            }
            out.push(GeomAnchorEntry {
                handle: handle.to_string(),
                etype,
                layer: layer.to_string(),
                shape: GeomAnchorShape::Point(*p, "vertex"),
            });
        }
        let seg_n = if closed && pts.len() > 2 {
            pts.len()
        } else {
            pts.len().saturating_sub(1)
        };
        for i in 0..seg_n {
            if out.len() >= MAX_GEOM_ANCHORS {
                return;
            }
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            out.push(GeomAnchorEntry {
                handle: handle.to_string(),
                etype,
                layer: layer.to_string(),
                shape: GeomAnchorShape::Segment(a, b),
            });
        }
    };
    match e {
        EntityType::Line(ln) => {
            if let (Some(a), Some(b)) = (xf(ln.start.x, ln.start.y), xf(ln.end.x, ln.end.y)) {
                push_poly_pts("LINE", &[a, b], false);
            }
        }
        EntityType::LwPolyline(lp) => {
            let pts: Vec<[f64; 2]> = lp
                .vertices
                .iter()
                .filter_map(|v| {
                    let (ox, oy) = ocs_xy(lp.normal.z, v.location.x, v.location.y);
                    xf(ox, oy)
                })
                .collect();
            push_poly_pts("LWPOLYLINE", &pts, lp.is_closed);
        }
        EntityType::Polyline2D(p2) => {
            let pts: Vec<[f64; 2]> = p2
                .vertices
                .iter()
                .filter_map(|v| {
                    let (ox, oy) = ocs_xy(p2.normal.z, v.location.x, v.location.y);
                    xf(ox, oy)
                })
                .collect();
            push_poly_pts("POLYLINE", &pts, p2.flags.is_closed());
        }
        EntityType::Circle(c) => {
            let (ox, oy) = ocs_xy(c.normal.z, c.center.x, c.center.y);
            if let Some(cp) = xf(ox, oy) {
                out.push(GeomAnchorEntry {
                    handle: handle.to_string(),
                    etype: "CIRCLE",
                    layer: layer.to_string(),
                    shape: GeomAnchorShape::Point(cp, "center"),
                });
            }
        }
        EntityType::Arc(a) => {
            let (ox, oy) = ocs_xy(a.normal.z, a.center.x, a.center.y);
            if let Some(cp) = xf(ox, oy) {
                out.push(GeomAnchorEntry {
                    handle: handle.to_string(),
                    etype: "ARC",
                    layer: layer.to_string(),
                    shape: GeomAnchorShape::Point(cp, "center"),
                });
            }
            for ang in [a.start_angle, a.end_angle] {
                if out.len() >= MAX_GEOM_ANCHORS {
                    break;
                }
                let (epx, epy) = ocs_xy(
                    a.normal.z,
                    a.center.x + a.radius * ang.cos(),
                    a.center.y + a.radius * ang.sin(),
                );
                if let Some(ep) = xf(epx, epy) {
                    out.push(GeomAnchorEntry {
                        handle: handle.to_string(),
                        etype: "ARC",
                        layer: layer.to_string(),
                        shape: GeomAnchorShape::Point(ep, "vertex"),
                    });
                }
            }
        }
        _ => {}
    }
}

fn point_to_segment_dist(px: f64, py: f64, a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-18 {
        return (px - a[0]).hypot(py - a[1]);
    }
    let t = (((px - a[0]) * dx + (py - a[1]) * dy) / len2).clamp(0.0, 1.0);
    let qx = a[0] + t * dx;
    let qy = a[1] + t * dy;
    (px - qx).hypot(py - qy)
}

fn bind_dim_targets_rs(
    dims: &mut [DimItem],
    anchors: &[GeomAnchorEntry],
    texts: &[TextItem],
    bbox: Option<&BBoxDict>,
) {
    use rstar::primitives::GeomWithData;
    use rstar::{RTree, AABB};
    if dims.is_empty() || anchors.is_empty() {
        return;
    }
    let diag = bbox
        .map(|b| b.width.hypot(b.height))
        .unwrap_or(1.0)
        .max(1e-6);
    let mut hs: Vec<f64> = texts
        .iter()
        .map(|t| t.height.abs())
        .filter(|h| *h > 1e-6)
        .collect();
    let med_h = if hs.is_empty() {
        0.0
    } else {
        hs.sort_by(f64::total_cmp);
        hs[hs.len() / 2]
    };
    let snap_tol = (diag * 0.0025).max(med_h * 0.25).max(1e-5);

    let items: Vec<GeomWithData<rstar::primitives::Rectangle<[f64; 2]>, usize>> = anchors
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let (x0, y0, x1, y1) = match a.shape {
                GeomAnchorShape::Point(p, _) => (p[0], p[1], p[0], p[1]),
                GeomAnchorShape::Segment(p0, p1) => (
                    p0[0].min(p1[0]),
                    p0[1].min(p1[1]),
                    p0[0].max(p1[0]),
                    p0[1].max(p1[1]),
                ),
            };
            GeomWithData::new(
                rstar::primitives::Rectangle::from_corners([x0, y0], [x1, y1]),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(items);

    for d in dims.iter_mut() {
        let mut out: Vec<DimBoundTarget> = Vec::new();
        for (anchor_name, pt_opt) in [("defpoint1", d.defpoint1), ("defpoint2", d.defpoint2)] {
            let Some([px, py]) = pt_opt else {
                continue;
            };
            let env = AABB::from_corners([px - snap_tol, py - snap_tol], [px + snap_tol, py + snap_tol]);
            let mut hits: Vec<(u8, f64, &GeomAnchorEntry, &'static str)> = Vec::new();
            for item in tree.locate_in_envelope_intersecting(env) {
                let ent = &anchors[item.data];
                let (dist, kind, rank) = match ent.shape {
                    GeomAnchorShape::Point(p, k) => ((px - p[0]).hypot(py - p[1]), k, 0u8),
                    GeomAnchorShape::Segment(a, b) => (point_to_segment_dist(px, py, a, b), "edge", 1u8),
                };
                if dist <= snap_tol {
                    hits.push((rank, dist, ent, kind));
                }
            }
            hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            let mut seen_h: HashSet<String> = HashSet::new();
            for (_, dist, ent, kind) in hits {
                if !seen_h.insert(ent.handle.clone()) {
                    continue;
                }
                out.push(DimBoundTarget {
                    anchor: anchor_name,
                    handle: ent.handle.clone(),
                    etype: ent.etype.to_string(),
                    layer: ent.layer.clone(),
                    match_kind: kind,
                    dist: (dist * 10_000.0).round() / 10_000.0,
                });
                if seen_h.len() >= 2 {
                    break;
                }
            }
        }
        d.bound_targets = out;
    }
}

#[derive(Serialize, Clone)]
pub struct NativeTableItem {
    pub source: &'static str,
    pub layer: String,
    pub table_title: Option<String>,
    pub bbox: [f64; 4],
    pub row_count: usize,
    pub col_count: usize,
    pub cell_count: usize,
    pub rows: Vec<String>,
    pub grid: Vec<Vec<String>>,
    pub cells: Vec<GridCellItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
}

#[derive(Serialize, Clone)]
pub struct DesignNoteBlock {
    pub header: String,
    pub bbox: [f64; 4],
    pub line_count: usize,
    pub lines: Vec<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct TitleCandidate {
    pub text: String,
    pub cell: [usize; 2],
    pub score: f64,
    pub reasons: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct CalibratedScale {
    pub value: f64,
    pub n_dims: usize,
    pub spread: f64,
    pub confidence: &'static str,
}

#[derive(Serialize, Clone, Debug)]
pub struct OtherLayoutHint {
    pub name: String,
    pub entities: usize,
    pub texts: usize,
    pub hint: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct RejectedTitleField {
    pub field: String,
    pub value: String,
    pub reason: &'static str,
}

#[derive(Serialize, Clone)]
pub struct TitleBlockInfo {
    pub source: &'static str,
    pub bbox: [f64; 4],
    pub company: Option<String>,
    pub project: Option<String>,
    pub drawing_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawing_title_candidate: Option<TitleCandidate>,
    pub drawing_no: Option<String>,
    pub scale: Option<String>,
    pub date: Option<String>,
    pub fields: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields_rejected: Vec<RejectedTitleField>,
    pub raw_rows: Vec<String>,
    #[serde(default)]
    pub title_block_raw_cells: Vec<(String, String)>,
    #[serde(default)]
    pub grid: Vec<Vec<String>>,
}

#[derive(Serialize, Clone)]
pub struct VerticalLabelItem {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub bbox: [f64; 4],
    pub char_count: usize,
    pub layer: String,
}

#[derive(Serialize, Clone)]
pub struct CalloutClusterItem {
    /// Combined top-to-bottom callout text joined with spaces (e.g. "7#Station (630KVA)")
    pub text: String,
    /// Individual stacked lines ordered top-to-bottom
    pub lines: Vec<String>,
    /// Visual center of the stacked callout
    pub x: f64,
    pub y: f64,
    /// Tight world bounding box [xmin, ymin, xmax, ymax]
    pub bbox: [f64; 4],
    /// Entity handles of constituent text items (when available)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handles: Vec<String>,
    /// Distinct layers involved across the stacked lines
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<String>,
    /// True when a horizontal leader/landing bar separates or anchors the stacked lines
    pub has_leader_bar: bool,
}

#[derive(Serialize, Clone)]
pub struct TextRowItem {
    pub y: f64,
    pub x_min: f64,
    pub x_max: f64,
    pub line: String,
}

#[derive(Serialize, Clone)]
pub struct GridCellItem {
    pub r0: usize,
    pub c0: usize,
    pub rowspan: usize,
    pub colspan: usize,
    pub text: String,
    #[serde(skip_serializing)]
    pub area_ratio: f64,
}

#[derive(Serialize, Clone)]
pub struct GridTableItem {
    pub source: &'static str,
    pub table_title: Option<String>,
    pub bbox: [f64; 4],
    pub row_count: usize,
    pub col_count: usize,
    pub cell_count: usize,
    pub rows: Vec<String>,
    pub grid: Vec<Vec<String>>,
    pub cells: Vec<GridCellItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle_deg: Option<f64>,
}

pub(crate) fn estimate_cad_text_width(text: &str, height: f64, width_factor: f64) -> f64 {
    let wf = if width_factor.is_finite() && width_factor > 0.1 {
        width_factor.clamp(0.35, 1.8)
    } else {
        0.85
    };
    let mut max_line_units = 0.0f64;
    let mut cur = 0.0f64;
    for ch in text.chars() {
        if ch == '\n' || ch == '\r' {
            max_line_units = max_line_units.max(cur);
            cur = 0.0;
        } else if ch.is_ascii() {
            cur += 0.58;
        } else {
            cur += 0.96;
        }
    }
    max_line_units.max(cur) * height.abs() * wf
}

fn text_entity_visual_center_ocs(
    t: &acadrust::entities::Text,
    txt: &str,
    text_styles: &HashMap<String, (f64, f64)>,
) -> (f64, f64) {
    let (eff_wf, h) = resolve_style_wf_h(text_styles, &t.style, Some(t.width_factor), t.height, 0.88);
    let v_align_default = match t.vertical_alignment {
        TextVerticalAlignment::Top => 1.0,
        TextVerticalAlignment::Middle => 0.5,
        _ => 0.0,
    };
    let (align_x, align_y, anchor, est_w) = match t.horizontal_alignment {
        TextHorizontalAlignment::Center => (
            0.5,
            v_align_default,
            t.alignment_point.unwrap_or(t.insertion_point),
            estimate_cad_text_width(txt, h, eff_wf),
        ),
        TextHorizontalAlignment::Middle => (
            0.5,
            0.5,
            t.alignment_point.unwrap_or(t.insertion_point),
            estimate_cad_text_width(txt, h, eff_wf),
        ),
        TextHorizontalAlignment::Right => (
            1.0,
            v_align_default,
            t.alignment_point.unwrap_or(t.insertion_point),
            estimate_cad_text_width(txt, h, eff_wf),
        ),
        TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => {
            let p0 = t.insertion_point;
            let p1 = t.alignment_point.unwrap_or(p0);
            let span = (p1.x - p0.x).hypot(p1.y - p0.y);
            let w = if span > 1e-3 {
                span
            } else {
                estimate_cad_text_width(txt, h, eff_wf)
            };
            (0.0, v_align_default, p0, w)
        }
        _ => {
            let pt = if matches!(
                t.vertical_alignment,
                TextVerticalAlignment::Top | TextVerticalAlignment::Middle
            ) {
                t.alignment_point.unwrap_or(t.insertion_point)
            } else {
                t.insertion_point
            };
            (0.0, v_align_default, pt, estimate_cad_text_width(txt, h, eff_wf))
        }
    };
    let (ox, oy) = ocs_xy(t.normal.z, anchor.x, anchor.y);
    let dx = (0.5 - align_x) * est_w;
    let dy = (0.5 - align_y) * h;
    let cr = t.rotation.cos();
    let sr = t.rotation.sin();
    (ox + dx * cr - dy * sr, oy + dx * sr + dy * cr)
}

fn mtext_entity_visual_center_wcs(
    m: &acadrust::entities::MText,
    txt: &str,
    text_styles: &HashMap<String, (f64, f64)>,
) -> (f64, f64) {
    let (base_wf, base_h) = resolve_style_wf_h(text_styles, &m.style, None, m.height, 0.78);
    let (h, eff_wf) = parse_mtext_leading_hw(&m.value, base_h, base_wf);
    let (align_x, align_y) = match m.attachment_point {
        AttachmentPoint::TopLeft => (0.0, 1.0),
        AttachmentPoint::TopCenter => (0.5, 1.0),
        AttachmentPoint::TopRight => (1.0, 1.0),
        AttachmentPoint::MiddleLeft => (0.0, 0.5),
        AttachmentPoint::MiddleCenter => (0.5, 0.5),
        AttachmentPoint::MiddleRight => (1.0, 0.5),
        AttachmentPoint::BottomLeft => (0.0, 0.0),
        AttachmentPoint::BottomCenter => (0.5, 0.0),
        AttachmentPoint::BottomRight => (1.0, 0.0),
    };
    let raw_w = estimate_cad_text_width(txt, h, eff_wf);
    let vis_w = if m.rectangle_width.is_finite() && m.rectangle_width > h * 0.5 {
        raw_w.min(m.rectangle_width)
    } else {
        raw_w
    };
    let n_lines = if m.rectangle_width.is_finite() && m.rectangle_width > h * 0.5 {
        ((raw_w / m.rectangle_width).ceil() as usize).max(txt.lines().count().max(1))
    } else {
        txt.lines().count().max(1)
    };
    let total_h = (n_lines as f64) * h * 1.25;
    let dx = (0.5 - align_x) * vis_w;
    let dy = (0.5 - align_y) * total_h;
    let cr = m.rotation.cos();
    let sr = m.rotation.sin();
    (
        m.insertion_point.x + dx * cr - dy * sr,
        m.insertion_point.y + dx * sr + dy * cr,
    )
}

fn find_table_title_rs(texts: &[TextItem], bbox: [f64; 4], row_h: f64) -> Option<String> {
    let [tx0, _ty0, tx1, ty1] = bbox;
    let tw = (tx1 - tx0).max(1e-6);
    let mid_x = 0.5 * (tx0 + tx1);
    let mut best: Option<(f64, String)> = None;
    for t in texts {
        if t.etype == "ACAD_TABLE_CELL" {
            continue;
        }
        let s = t.text.trim();
        if s.chars().count() < 2 || s.chars().count() > 60 {
            continue;
        }
        let max_gap = (row_h * 3.8)
            .max(t.height.abs() * 3.8)
            .max(row_h * 0.5)
            .max(1e-4);
        let dy = t.cy - ty1;
        if dy <= 0.0 || dy > max_gap {
            continue;
        }
        if t.cx < tx0 - tw * 0.1 || t.cx > tx1 + tw * 0.1 {
            continue;
        }
        let su = s.to_ascii_uppercase();
        let is_table_kw = s.ends_with('表')
            || s.contains("一览表")
            || s.contains("特性表")
            || s.contains("参数表")
            || s.contains("汇总表")
            || s.contains("工程量表")
            || s.contains("材料表")
            || s.contains("设备表")
            || s.contains("图例")
            || su.contains("TABLE")
            || su.contains("SCHEDULE")
            || su == "BOM"
            || su.contains("BOM ")
            || su.contains(" BOM")
            || su.contains("BILL OF MATERIALS")
            || su.contains("LEGEND")
            || su.contains("LIST")
            || su.contains("SUMMARY");
        if !is_table_kw && (t.cx - mid_x).abs() > tw * 0.35 {
            continue;
        }
        // Score: prefer closer to top border, centered, and containing table keyword
        let center_pen = ((t.cx - mid_x).abs() / tw) * row_h;
        let kw_bonus = if is_table_kw { -row_h * 1.5 } else { 0.0 };
        let score = dy + center_pen + kw_bonus;
        if best.as_ref().map(|(bs, _)| score < *bs).unwrap_or(true) {
            best = Some((score, s.to_string()));
        }
    }
    best.map(|(_, s)| s)
}

#[derive(Serialize, Clone, Debug)]
pub struct UnitMismatchWarning {
    pub header_insunits: i16,
    pub header_unit: String,
    pub declared_unit: String,
    pub header_scale_to_m: f64,
    pub declared_scale_to_m: f64,
    pub suggested_length_scale_to_m: f64,
    pub suggested_area_scale_to_m2: f64,
    pub area_ratio_vs_header: f64,
    pub evidence: String,
    pub message: String,
}

/// Detect explicit drawing-unit declarations in design notes / text annotations
/// (e.g. "图中高程以m计，其余尺寸均以cm计" or "ALL DIMENSIONS IN CM") that conflict
/// with the CAD header `$INSUNITS` value (commonly left at template default `4 = mm`).
pub fn detect_unit_mismatch_from_texts<'a>(
    header_insunits: i16,
    texts: impl IntoIterator<Item = &'a str>,
) -> Option<UnitMismatchWarning> {
    use regex::Regex;
    use std::sync::OnceLock;

    static CM_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static MM_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static M_RE: OnceLock<Option<Regex>> = OnceLock::new();

    let cm_re = CM_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:(?:其余|其它|其他|尺寸|图中尺寸|本图尺寸|均)[^\n。；;]{0,12}(?:以|为)\s*(?:cm|厘米)\s*计?|单位\s*[：:为]\s*(?:cm|厘米)(?:[^A-Za-z]|$)|all\s+dimensions?\s+(?:are\s+)?in\s+(?:cm|centimeters?))").ok()
    });
    let mm_re = MM_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:(?:其余|其它|其他|尺寸|图中尺寸|本图尺寸|均)[^\n。；;]{0,12}(?:以|为)\s*(?:mm|毫米)\s*计?|单位\s*[：:为]\s*(?:mm|毫米)(?:[^A-Za-z]|$)|all\s+dimensions?\s+(?:are\s+)?in\s+(?:mm|millimeters?))").ok()
    });
    let m_re = M_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:(?:其余|其它|其他|尺寸|图中尺寸|本图尺寸|均)[^\n。；;]{0,12}(?:以|为)\s*(?:m|米)\s*计|单位\s*[：:为]\s*(?:m|米)(?:[^mA-Za-z]|$)|all\s+dimensions?\s+(?:are\s+)?in\s+meters?)").ok()
    });

    // Check cm & mm first because notes like "高程以m计，其余尺寸均以cm计" declare cm as the primary unit.
    let mut detected: Option<(i16, &'static str, f64, f64, String)> = None;
    for raw in texts {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if cm_re.as_ref().is_some_and(|r| r.is_match(trimmed)) {
            let ev: String = trimmed.chars().take(120).collect();
            detected = Some((5, "centimeters", 1e-2, 1e-4, ev));
            break;
        }
        if mm_re.as_ref().is_some_and(|r| r.is_match(trimmed)) {
            let ev: String = trimmed.chars().take(120).collect();
            detected = Some((4, "millimeters", 1e-3, 1e-6, ev));
            break;
        }
        if detected.is_none() && m_re.as_ref().is_some_and(|r| r.is_match(trimmed)) {
            // Skip elevation-only clauses like "高程以m计" when not followed by a global dimension statement
            if !trimmed.contains("高程以") && !trimmed.contains("标高以") {
                let ev: String = trimmed.chars().take(120).collect();
                detected = Some((6, "meters", 1.0, 1.0, ev));
            }
        }
    }

    let (decl_code, decl_name, decl_len_m, decl_area_m2, evidence) = detected?;
    if decl_code == header_insunits {
        return None;
    }
    // Unitless (0) defaults to mm in area calculators; only warn when declared unit differs from mm.
    if header_insunits == 0 && decl_code == 4 {
        return None;
    }
    let (hdr_name, hdr_area_m2) = match header_insunits {
        0 => ("unitless (default mm)", 1e-6),
        1 => ("inches", 0.0254 * 0.0254),
        2 => ("feet", 0.3048 * 0.3048),
        4 => ("millimeters", 1e-6),
        5 => ("centimeters", 1e-4),
        6 => ("meters", 1.0),
        _ => ("other", 1e-6),
    };
    let ratio = decl_area_m2 / hdr_area_m2;
    let message = format!(
        "Drawing notes declare unit '{decl_name}', conflicting with header $INSUNITS={header_insunits} ({hdr_name}). Reported m² values using $INSUNITS differ by {ratio:.4}x; multiply length by {decl_len_m} and area by {decl_area_m2} for true meters/m²."
    );
    Some(UnitMismatchWarning {
        header_insunits,
        header_unit: hdr_name.to_string(),
        declared_unit: decl_name.to_string(),
        header_scale_to_m: hdr_area_m2.sqrt(),
        declared_scale_to_m: decl_len_m,
        suggested_length_scale_to_m: decl_len_m,
        suggested_area_scale_to_m2: decl_area_m2,
        area_ratio_vs_header: (ratio * 10000.0).round() / 10000.0,
        evidence,
        message,
    })
}

/// Parse the first positive floating-point number from a dimension display string.
pub(crate) fn parse_first_positive_dim_number(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            let mut seen_dot = false;
            while i < bytes.len() {
                let b = bytes[i];
                if b.is_ascii_digit() {
                    i += 1;
                } else if b == b'.' && !seen_dot {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if let Ok(v) = s[start..i].parse::<f64>() {
                if v.is_finite() && v > 0.0 {
                    return Some(v);
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Compute dimension-calibrated scale `{value, n_dims, spread, confidence}` from linear
/// non-override `shown_value / measured_cad` ratios.
pub(crate) fn compute_calibrated_scale_from_ratios(raw_ratios: &[f64]) -> Option<CalibratedScale> {
    let mut ratios: Vec<f64> = raw_ratios
        .iter()
        .copied()
        .filter(|&r| r.is_finite() && r > 1e-4 && r < 1e5)
        .collect();
    if ratios.is_empty() {
        return None;
    }
    ratios.sort_by(f64::total_cmp);
    let n = ratios.len();
    let median = if n % 2 == 1 {
        ratios[n / 2]
    } else {
        0.5 * (ratios[n / 2 - 1] + ratios[n / 2])
    };
    if !median.is_finite() || median <= 1e-9 {
        return None;
    }
    let mut rel_devs: Vec<f64> = ratios
        .iter()
        .map(|&r| (r - median).abs() / median)
        .collect();
    rel_devs.sort_by(f64::total_cmp);
    let p80_idx = ((n * 80) / 100).min(n - 1);
    let spread = rel_devs[p80_idx];
    let confidence = if n >= 3 && spread <= 0.02 {
        "high"
    } else if n >= 2 && spread <= 0.10 {
        "medium"
    } else {
        "low"
    };
    let r4 = |v: f64| (v * 10_000.0).round() / 10_000.0;
    Some(CalibratedScale {
        value: r4(median),
        n_dims: n,
        spread: r4(spread),
        confidence,
    })
}

pub(crate) fn compute_calibrated_scale_from_dims(dims: &[DimItem]) -> Option<CalibratedScale> {
    let mut ratios = Vec::new();
    for d in dims {
        if d.dim_type
            .as_deref()
            .is_some_and(|dt| dt.to_ascii_lowercase().contains("angular"))
        {
            continue;
        }
        if d.shown.contains('°') || d.shown.to_ascii_lowercase().contains("%%d") {
            continue;
        }
        let ov = d.override_txt.trim();
        let is_explicit_override = !ov.is_empty() && !ov.contains("<>");
        if is_explicit_override {
            continue;
        }
        let Some(meas) = d.measured_cad.filter(|m| m.is_finite() && m.abs() > 1e-6) else {
            continue;
        };
        if let Some(shown_v) = parse_first_positive_dim_number(&d.shown) {
            let r = shown_v / meas.abs();
            if r.is_finite() && r > 1e-4 && r < 1e5 {
                ratios.push(r);
            }
        }
    }
    compute_calibrated_scale_from_ratios(&ratios)
}

/// Resolve `(cad_unit_to_meters, scale_source, unavailable_reason, should_emit_unit_warning)`
/// using priority: explicit override -> calibrated dims (+ note / $INSUNITS) -> null when uncalibrated.
pub(crate) fn resolve_area_m2_calibration(
    explicit_to_m: Option<f64>,
    scale_arg: Option<f64>,
    header_insunits: i16,
    header_to_m: Option<f64>,
    raw_unit_mismatch: Option<&UnitMismatchWarning>,
    calibrated: Option<&CalibratedScale>,
) -> (Option<f64>, String, Option<String>, bool) {
    if explicit_to_m.is_some() || scale_arg.is_some() {
        let m = explicit_to_m.or(header_to_m);
        let reason = if m.is_none() {
            Some("unitless_header_requires_explicit_unit".to_string())
        } else {
            None
        };
        return (m, "explicit_override".to_string(), reason, false);
    }

    let declared_to_m = raw_unit_mismatch.map(|w| w.declared_scale_to_m);
    let hdr_valid_to_m = if header_insunits != 0 { header_to_m } else { None };

    if let Some(cal) = calibrated {
        if cal.n_dims >= 2 && cal.spread > 0.10 {
            let warn = raw_unit_mismatch.is_some();
            return (
                None,
                "uncalibrated".to_string(),
                Some(format!("dim_scale_spread_gt_10pct({:.1}%)", cal.spread * 100.0)),
                warn,
            );
        }
        // Consistent calibrating dimensions (spread <= 10%)
        if let Some(dm) = declared_to_m {
            // Note declared display-dim unit + consistent dim ratio resolves true meters cleanly;
            // suppress noisy template-$INSUNITS mismatch warning since m2 is calibrated accurately.
            return (
                Some(cal.value * dm),
                "calibrated_dims_and_note".to_string(),
                None,
                false,
            );
        }
        if let Some(hm) = hdr_valid_to_m {
            return (
                Some(cal.value * hm),
                "calibrated_dims_and_insunits".to_string(),
                None,
                false,
            );
        }
        return (
            None,
            "uncalibrated".to_string(),
            Some("unitless_header_and_no_unit_note".to_string()),
            false,
        );
    }

    // Zero calibrating dimensions -> never fabricate m2 from unverified $INSUNITS template defaults.
    // Because m2 is null (not computed from $INSUNITS), do not emit a spurious "$INSUNITS m² mismatch"
    // warning; keep unit_mismatch_warning strictly for genuine multi-source contradictions (e.g.
    // high-spread dimensions conflicting with note/$INSUNITS).
    (
        None,
        "uncalibrated".to_string(),
        Some("no_calibrating_dimensions".to_string()),
        false,
    )
}

pub fn detect_unit_mismatch_for_doc(
    doc: &CadDocument,
    ents: &[&EntityType],
) -> Option<UnitMismatchWarning> {
    fn collect_unit_texts_rec(
        doc: &CadDocument,
        e: &EntityType,
        depth: usize,
        stack: &mut Vec<String>,
        out: &mut Vec<String>,
    ) {
        if depth > MAX_BLOCK_DEPTH || out.len() >= 2000 {
            return;
        }
        match e {
            EntityType::MText(m) => {
                let s = strip_mtext_formatting(&m.value);
                if !s.is_empty() {
                    out.push(s);
                }
            }
            EntityType::Text(t) => {
                let s = decode_cad_text_rs(&t.value);
                if !s.is_empty() {
                    out.push(s);
                }
            }
            EntityType::Insert(ins) => {
                for att in &ins.attributes {
                    let s = decode_cad_text_rs(&att.value);
                    if !s.is_empty() {
                        out.push(s);
                    }
                }
                if check_block_expand(depth, &ins.block_name, stack) == BlockExpandGuard::Allow {
                    if let Some(br) = doc.block_records.get(&ins.block_name) {
                        stack.push(ins.block_name.clone());
                        for &bh in &br.entity_handles {
                            if let Some(be) = doc.get_entity(bh) {
                                collect_unit_texts_rec(doc, be, depth + 1, stack, out);
                            }
                        }
                        stack.pop();
                    }
                }
            }
            _ => {}
        }
    }

    let mut snippets: Vec<String> = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    for &e in ents {
        collect_unit_texts_rec(doc, e, 0, &mut stack, &mut snippets);
    }
    detect_unit_mismatch_from_texts(
        doc.header.insertion_units,
        snippets.iter().map(|s| s.as_str()),
    )
}

#[derive(Serialize, Clone, Debug)]
pub struct DynamicFieldItem {
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_handle: Option<String>,
    pub evaluator_id: String,
    pub code: String,
    pub format: String,
    pub value: String,
    #[serde(default)]
    pub referenced_handles: Vec<String>,
}

#[derive(Serialize, Clone)]
pub struct InspectOutput {
    pub probe: ProbeInfo,
    pub active_layout: String,
    pub raw_layout: String,
    pub ucs_deg: f64,
    pub visible_entities: usize,
    pub bbox: Option<BBoxDict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_bbox: Option<BBoxDict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extents_bbox: Option<BBoxDict>,
    #[serde(default)]
    pub bbox_outliers_excluded: usize,
    pub layouts: Vec<LayoutSummary>,
    pub rich_other_layouts: Vec<LayoutSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_layouts: Vec<OtherLayoutHint>,
    pub entity_types: BTreeMap<String, usize>,
    pub layers_counts: BTreeMap<String, usize>,
    pub aci_counts: BTreeMap<u16, usize>,
    pub texts: Vec<TextItem>,
    #[serde(skip_serializing)]
    pub text_rows: Vec<TextRowItem>,
    pub vertical_labels: Vec<VerticalLabelItem>,
    #[serde(default)]
    pub callout_clusters: Vec<CalloutClusterItem>,
    pub dims: Vec<DimItem>,
    pub native_tables: Vec<NativeTableItem>,
    pub grid_tables: Vec<GridTableItem>,
    #[serde(default)]
    pub grid_tables_total: usize,
    #[serde(default)]
    pub grid_tables_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_tables_skipped_reason: Option<String>,
    pub design_notes: Vec<DesignNoteBlock>,
    pub title_block: Option<TitleBlockInfo>,
    pub xrefs: Vec<String>,
    pub has_3d: BTreeMap<String, usize>,
    /// Deprecated compatibility field (kept for v10->v11 window); prefer `degraded` + `degraded_reasons`.
    pub needs_oda_fallback: bool,
    /// Deprecated compatibility field (kept for v10->v11 window); prefer `degraded_reasons`.
    pub oda_fallback_reason: Option<String>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_scale: Option<CalibratedScale>,
    pub warning_counts: BTreeMap<String, usize>,
    pub warning_samples: BTreeMap<String, Vec<String>>,
    /// Compact R*Tree rows: (handle_hex, dxftype, layer, aci, xmin, ymin, xmax, ymax)
    #[serde(skip_serializing)]
    pub entity_rows: Vec<(String, String, String, u16, f64, f64, f64, f64)>,
    pub geodata: Option<tiles::GeoDataInfo>,
    pub diagonal_headers: Vec<advanced_tables::DiagonalHeaderInfo>,
    pub stitched_tables: Vec<advanced_tables::StitchedTableItem>,
    pub ole_tables: Vec<advanced_tables::OleTableItem>,
    pub xref_status: Vec<fidelity_ext::XrefStatusItem>,
    #[serde(default)]
    pub missing_shx_fonts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_mismatch_warning: Option<UnitMismatchWarning>,
    #[serde(default)]
    pub depth_truncated_count: usize,
    #[serde(default)]
    pub cycle_refs_count: usize,
    #[serde(default)]
    pub stitched_tokens_total: usize,
    #[serde(default)]
    pub dynamic_fields: Vec<DynamicFieldItem>,
    /// Dominant sheet text rotation angle (radians) normalized internally during layout analysis.
    /// Zero for standard upright sheets; used by `batch_frames` to share canonical frame orientation.
    #[doc(hidden)]
    #[serde(skip_serializing)]
    pub layout_rot_rad: f64,
    #[doc(hidden)]
    #[serde(skip_serializing)]
    pub layout_canon_bbox: Option<BBoxDict>,
    #[doc(hidden)]
    #[serde(skip_serializing)]
    pub layout_canon_grid_bboxes: Vec<[f64; 4]>,
    #[doc(hidden)]
    #[serde(skip_serializing)]
    pub layout_canon_note_bboxes: Vec<[f64; 4]>,
    #[doc(hidden)]
    #[serde(skip_serializing)]
    pub layout_canon_tb_bbox: Option<[f64; 4]>,
}

#[derive(Serialize, Clone)]
pub struct BlockStatRow {
    pub block: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_block: Option<String>,
    pub count: usize,
    pub layers: Vec<String>,
    pub dynamic_count: usize,
    pub sample_attribs: Vec<BTreeMap<String, String>>,
}

#[derive(Serialize, Clone)]
pub struct LayerStatRow {
    pub layer: String,
    pub entity_count: usize,
    pub total_length: f64,
    pub closed_area: f64,
    pub types: BTreeMap<String, usize>,
}

#[derive(Serialize, Clone)]
pub struct StatsOutput {
    pub probe: ProbeInfo,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub total_visible_entities: usize,
    pub total_inserts: usize,
    pub total_linear_length: f64,
    pub total_closed_area: f64,
    #[serde(default)]
    pub total_net_area: f64,
    #[serde(default)]
    pub total_gross_area: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_m2_declared: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_scale: Option<CalibratedScale>,
    #[serde(default)]
    pub scale_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2_unavailable_reason: Option<String>,
    pub by_block: Vec<BlockStatRow>,
    pub by_layer: Vec<LayerStatRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_mismatch_warning: Option<UnitMismatchWarning>,
    #[serde(default)]
    pub depth_truncated_count: usize,
    #[serde(default)]
    pub cycle_refs_count: usize,
    #[serde(default)]
    pub invalid_entities_skipped: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measure_unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measure_scale: Option<f64>,
}

// ---------------------------------------------------------------------------
// Phase 4.5: Debug-only heuristic trigger telemetry (compiled to no-op in release)
// ---------------------------------------------------------------------------
pub mod rule_telemetry {
    #[cfg(debug_assertions)]
    use std::collections::BTreeMap;
    #[cfg(debug_assertions)]
    use std::sync::{Mutex, OnceLock};

    #[cfg(debug_assertions)]
    static COUNTS: OnceLock<Mutex<BTreeMap<&'static str, u64>>> = OnceLock::new();

    #[inline]
    pub fn record_hit(_rule: &'static str) {
        #[cfg(debug_assertions)]
        {
            let lock = COUNTS.get_or_init(|| Mutex::new(BTreeMap::new()));
            if let Ok(mut guard) = lock.lock() {
                *guard.entry(_rule).or_insert(0) += 1;
            }
        }
    }

    #[cfg(debug_assertions)]
    pub fn snapshot() -> BTreeMap<&'static str, u64> {
        let lock = COUNTS.get_or_init(|| Mutex::new(BTreeMap::new()));
        lock.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// Phase 4.3: Rotation normalization helpers (dominant text orientation)
// ---------------------------------------------------------------------------
pub(crate) fn rot_bbox_aabb(bb: [f64; 4], cos_a: f64, sin_a: f64) -> [f64; 4] {
    let corners = [
        rot_xy(bb[0], bb[1], cos_a, sin_a),
        rot_xy(bb[2], bb[1], cos_a, sin_a),
        rot_xy(bb[2], bb[3], cos_a, sin_a),
        rot_xy(bb[0], bb[3], cos_a, sin_a),
    ];
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for (x, y) in corners {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    round_bbox4_like_inspect([x0, y0, x1, y1])
}

pub(crate) fn rotate_text_item_copy(t: &TextItem, cos_a: f64, sin_a: f64) -> TextItem {
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let (nx, ny) = rot_xy(t.x, t.y, cos_a, sin_a);
    let (ncx, ncy) = rot_xy(t.cx, t.cy, cos_a, sin_a);
    let mut out = t.clone();
    out.x = r2(nx);
    out.y = r2(ny);
    out.cx = ncx;
    out.cy = ncy;
    out
}

/// Detect the dominant sheet text orientation angle (in radians, wrapped to `(-pi, pi]`)
/// in the current output coordinate frame using character-weighted circular histogram mode,
/// and return the per-text samples `(out_x, out_y, angle_rad, char_weight)` so callers can
/// verify whether an axis-aligned outer border / title block already holds upright (`~0°`) text.
/// Returns `0.0` for standard upright drawings (`|angle| <= 2°`) or when no dominant orientation
/// accounts for >= 55% of non-whitespace text characters (min 20 chars).
pub(crate) fn detect_dominant_text_angle_with_samples(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    do_rot: bool,
    ucs_deg: f64,
) -> (f64, Vec<(f64, f64, f64, usize)>) {
    use std::f64::consts::{PI, TAU};
    let ucs_offset = if do_rot { -ucs_deg.to_radians() } else { 0.0 };
    let (ucs_cos, ucs_sin) = (ucs_offset.cos(), ucs_offset.sin());
    let mut samples: Vec<(f64, f64, f64, usize)> = Vec::with_capacity(256);

    #[allow(clippy::too_many_arguments)]
    fn walk_angles(
        doc: &CadDocument,
        e: &EntityType,
        layer_states: &HashMap<String, LayerState>,
        mat: [f64; 6],
        parent_layer: &str,
        do_rot: bool,
        ucs_offset: f64,
        ucs_cos: f64,
        ucs_sin: f64,
        depth: usize,
        stack: &mut Vec<String>,
        out: &mut Vec<(f64, f64, f64, usize)>,
    ) {
        if out.len() >= 4000 {
            return;
        }
        let raw_ly = &e.common().layer;
        let eff_ly = if depth > 0 && (raw_ly.is_empty() || raw_ly == "0") && !parent_layer.is_empty() {
            parent_layer
        } else {
            raw_ly.as_str()
        };
        if e.common().invisible
            || !layer_states
                .get(&eff_ly.to_ascii_lowercase())
                .map(|ls| ls.visible)
                .unwrap_or(true)
        {
            return;
        }
        let dir_angle = |local_ang: f64| -> Option<f64> {
            if !local_ang.is_finite() {
                return None;
            }
            let dx = mat[0] * local_ang.cos() + mat[1] * local_ang.sin();
            let dy = mat[2] * local_ang.cos() + mat[3] * local_ang.sin();
            if dx.hypot(dy) <= 1e-12 {
                return None;
            }
            Some((dy.atan2(dx) + ucs_offset).rem_euclid(TAU))
        };
        let out_xy = |lx: f64, ly: f64| -> (f64, f64) {
            let wx = mat[0] * lx + mat[1] * ly + mat[4];
            let wy = mat[2] * lx + mat[3] * ly + mat[5];
            if do_rot {
                rot_xy(wx, wy, ucs_cos, ucs_sin)
            } else {
                (wx, wy)
            }
        };
        let char_weight = |s: &str| -> usize { s.chars().filter(|c| !c.is_whitespace()).count() };
        match e {
            EntityType::Text(t) => {
                let w = char_weight(&decode_cad_text_rs(&t.value));
                if w > 0 {
                    if let Some(a) = dir_angle(t.rotation) {
                        let (ox, oy) = out_xy(t.insertion_point.x, t.insertion_point.y);
                        out.push((ox, oy, a, w));
                    }
                }
            }
            EntityType::MText(m) => {
                let w = char_weight(&strip_mtext_formatting(&m.value));
                if w > 0 {
                    if let Some(a) = dir_angle(m.rotation) {
                        let (ox, oy) = out_xy(m.insertion_point.x, m.insertion_point.y);
                        out.push((ox, oy, a, w));
                    }
                }
            }
            EntityType::MultiLeader(ml) => {
                let w = char_weight(&strip_mtext_formatting(&ml.context.text_string));
                if w > 0 {
                    let td = ml.context.text_direction;
                    let local_ang = if td.x.hypot(td.y) > 1e-9 {
                        td.y.atan2(td.x)
                    } else {
                        0.0
                    };
                    if let Some(a) = dir_angle(local_ang) {
                        let (ox, oy) = out_xy(ml.context.text_location.x, ml.context.text_location.y);
                        out.push((ox, oy, a, w));
                    }
                }
            }
            EntityType::Insert(ins) => {
                for att in &ins.attributes {
                    if att.flags.invisible || att.common.invisible {
                        continue;
                    }
                    let w = char_weight(&decode_cad_text_rs(&att.value));
                    if w > 0 {
                        if let Some(a) = dir_angle(att.rotation) {
                            let (ox, oy) = out_xy(att.insertion_point.x, att.insertion_point.y);
                            out.push((ox, oy, a, w));
                        }
                    }
                }
                if check_block_expand(depth, &ins.block_name, stack) == BlockExpandGuard::Allow {
                    if let Some(br) = doc.block_records.get(&ins.block_name) {
                        let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                        let sx = mir * ins.x_scale();
                        let sy = ins.y_scale();
                        let eff_rot = mir * ins.rotation;
                        let (cr, sr) = (eff_rot.cos(), eff_rot.sin());
                        let (la, lb, lc, ld) = (cr * sx, -sr * sy, sr * sx, cr * sy);
                        let ox = mir * ins.insert_point.x;
                        let oy = ins.insert_point.y;
                        let next_mat = [
                            mat[0] * la + mat[1] * lc,
                            mat[0] * lb + mat[1] * ld,
                            mat[2] * la + mat[3] * lc,
                            mat[2] * lb + mat[3] * ld,
                            mat[0] * ox + mat[1] * oy + mat[4],
                            mat[2] * ox + mat[3] * oy + mat[5],
                        ];
                        stack.push(ins.block_name.clone());
                        for &bh in &br.entity_handles {
                            if let Some(be) = doc.get_entity(bh) {
                                walk_angles(
                                    doc,
                                    be,
                                    layer_states,
                                    next_mat,
                                    eff_ly,
                                    do_rot,
                                    ucs_offset,
                                    ucs_cos,
                                    ucs_sin,
                                    depth + 1,
                                    stack,
                                    out,
                                );
                            }
                        }
                        stack.pop();
                    }
                }
            }
            _ => {}
        }
    }

    let mut stack = Vec::new();
    let ident = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for &e in ents {
        walk_angles(
            doc,
            e,
            layer_states,
            ident,
            "",
            do_rot,
            ucs_offset,
            ucs_cos,
            ucs_sin,
            0,
            &mut stack,
            &mut samples,
        );
    }
    let total_w: usize = samples.iter().map(|&(_, _, _, w)| w).sum();
    if total_w < 20 {
        return (0.0, samples);
    }
    let mut bins = [0usize; 360];
    for &(_, _, ang, w) in &samples {
        let deg = (ang.to_degrees().round() as i64).rem_euclid(360) as usize;
        bins[deg] += w;
    }
    // 3-degree circular smoothed window to absorb +/-1 deg rounding
    let mut best_deg = 0usize;
    let mut best_win = 0usize;
    for d in 0..360 {
        let win = bins[(d + 359) % 360] + bins[d] + bins[(d + 1) % 360];
        if win > best_win {
            best_win = win;
            best_deg = d;
        }
    }
    // Accumulate exact circular mean within +/-3 deg of the modal bin
    let peak_rad = (best_deg as f64).to_radians();
    let mut sum_sin = 0.0_f64;
    let mut sum_cos = 0.0_f64;
    let mut cluster_w = 0usize;
    for &(_, _, ang, w) in &samples {
        let mut diff = (ang - peak_rad + PI).rem_euclid(TAU) - PI;
        if diff < -PI {
            diff += TAU;
        }
        if diff.abs() <= 3.0_f64.to_radians() {
            sum_sin += (w as f64) * ang.sin();
            sum_cos += (w as f64) * ang.cos();
            cluster_w += w;
        }
    }
    if (cluster_w as f64) / (total_w as f64) < 0.55 {
        return (0.0, samples);
    }
    let mut mean_rad = sum_sin.atan2(sum_cos); // (-pi, pi]
    if mean_rad <= -PI {
        mean_rad += TAU;
    }
    if mean_rad.abs() <= 2.0_f64.to_radians() {
        return (0.0, samples);
    }
    (mean_rad, samples)
}

/// Fast geometric check for an axis-aligned (`0°`/`90°`) outer rectangular sheet border in the
/// current output coordinate frame. Used to prevent whole-sheet rotation from tilting an upright
/// sheet frame when a tilted main view (e.g. a 37° route alignment) holds > 55% of sheet text.
#[allow(clippy::too_many_arguments)]
fn has_axis_aligned_outer_border(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    bbox: Option<&BBoxDict>,
) -> bool {
    let Some(bb) = bbox else {
        return false;
    };
    if bb.width <= 1e-6 || bb.height <= 1e-6 {
        return false;
    }
    let mut top_x = (f64::INFINITY, f64::NEG_INFINITY);
    let mut bot_x = (f64::INFINITY, f64::NEG_INFINITY);
    let mut left_y = (f64::INFINITY, f64::NEG_INFINITY);
    let mut right_y = (f64::INFINITY, f64::NEG_INFINITY);
    let min_h_seg = bb.width * 0.15;
    let min_v_seg = bb.height * 0.15;
    let band_y = bb.height * 0.25;
    let band_x = bb.width * 0.25;
    let slope_tol = 0.025; // ~1.4 deg

    let mut feed_seg = |p0: (f64, f64), p1: (f64, f64)| {
        let (x0, y0) = if do_rot { rot_xy(p0.0, p0.1, cos_a, sin_a) } else { p0 };
        let (x1, y1) = if do_rot { rot_xy(p1.0, p1.1, cos_a, sin_a) } else { p1 };
        let dx = (x1 - x0).abs();
        let dy = (y1 - y0).abs();
        if dx >= min_h_seg && dy <= dx * slope_tol {
            let ym = 0.5 * (y0 + y1);
            let lx = x0.min(x1);
            let rx = x0.max(x1);
            if ym >= bb.ymax - band_y {
                top_x.0 = top_x.0.min(lx);
                top_x.1 = top_x.1.max(rx);
            }
            if ym <= bb.ymin + band_y {
                bot_x.0 = bot_x.0.min(lx);
                bot_x.1 = bot_x.1.max(rx);
            }
        } else if dy >= min_v_seg && dx <= dy * slope_tol {
            let xm = 0.5 * (x0 + x1);
            let by = y0.min(y1);
            let ty = y0.max(y1);
            if xm <= bb.xmin + band_x {
                left_y.0 = left_y.0.min(by);
                left_y.1 = left_y.1.max(ty);
            }
            if xm >= bb.xmax - band_x {
                right_y.0 = right_y.0.min(by);
                right_y.1 = right_y.1.max(ty);
            }
        }
    };

    fn walk_border_segs<F: FnMut((f64, f64), (f64, f64))>(
        doc: &CadDocument,
        e: &EntityType,
        layer_states: &HashMap<String, LayerState>,
        mat: [f64; 6],
        parent_layer: &str,
        depth: usize,
        seen: &mut usize,
        feed: &mut F,
    ) {
        if depth > 2 || *seen >= 20_000 {
            return;
        }
        let raw_ly = &e.common().layer;
        let eff_ly = if depth > 0 && (raw_ly.is_empty() || raw_ly == "0") && !parent_layer.is_empty() {
            parent_layer
        } else {
            raw_ly.as_str()
        };
        if e.common().invisible
            || !layer_states
                .get(&eff_ly.to_ascii_lowercase())
                .map(|ls| ls.visible)
                .unwrap_or(true)
        {
            return;
        }
        *seen += 1;
        let xf = |x: f64, y: f64| -> (f64, f64) {
            (mat[0] * x + mat[1] * y + mat[4], mat[2] * x + mat[3] * y + mat[5])
        };
        match e {
            EntityType::Line(l) => feed(xf(l.start.x, l.start.y), xf(l.end.x, l.end.y)),
            EntityType::LwPolyline(lp) => {
                let n = lp.vertices.len();
                if n >= 2 {
                    let segs = if lp.is_closed { n } else { n - 1 };
                    for i in 0..segs {
                        let a = lp.vertices[i];
                        let b = lp.vertices[(i + 1) % n];
                        if a.bulge.abs() <= 1e-4 {
                            let pa = ocs_to_wcs_xy(lp.normal, a.location.x, a.location.y, lp.elevation);
                            let pb = ocs_to_wcs_xy(lp.normal, b.location.x, b.location.y, lp.elevation);
                            feed(xf(pa.0, pa.1), xf(pb.0, pb.1));
                        }
                    }
                }
            }
            EntityType::Polyline2D(p) => {
                let n = p.vertices.len();
                if n >= 2 {
                    let segs = if p.flags.is_closed() { n } else { n - 1 };
                    for i in 0..segs {
                        let a = &p.vertices[i];
                        let b = &p.vertices[(i + 1) % n];
                        if a.bulge.abs() <= 1e-4 {
                            let pa = ocs_to_wcs_xy(p.normal, a.location.x, a.location.y, p.elevation);
                            let pb = ocs_to_wcs_xy(p.normal, b.location.x, b.location.y, p.elevation);
                            feed(xf(pa.0, pa.1), xf(pb.0, pb.1));
                        }
                    }
                }
            }
            EntityType::Insert(ins) if depth < 2 => {
                if let Some(br) = doc.block_records.get(&ins.block_name) {
                    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                    let sx = mir * ins.x_scale();
                    let sy = ins.y_scale();
                    let eff_rot = mir * ins.rotation;
                    let (cr, sr) = (eff_rot.cos(), eff_rot.sin());
                    let (la, lb, lc, ld) = (cr * sx, -sr * sy, sr * sx, cr * sy);
                    let ox = mir * ins.insert_point.x;
                    let oy = ins.insert_point.y;
                    let next_mat = [
                        mat[0] * la + mat[1] * lc,
                        mat[0] * lb + mat[1] * ld,
                        mat[2] * la + mat[3] * lc,
                        mat[2] * lb + mat[3] * ld,
                        mat[0] * ox + mat[1] * oy + mat[4],
                        mat[2] * ox + mat[3] * oy + mat[5],
                    ];
                    for &bh in &br.entity_handles {
                        if let Some(be) = doc.get_entity(bh) {
                            walk_border_segs(doc, be, layer_states, next_mat, eff_ly, depth + 1, seen, feed);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let mut seen = 0usize;
    let ident = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for &e in ents {
        walk_border_segs(doc, e, layer_states, ident, "", 0, &mut seen, &mut feed_seg);
    }
    let has_top = top_x.1 > top_x.0 && (top_x.1 - top_x.0) >= bb.width * 0.45;
    let has_bot = bot_x.1 > bot_x.0 && (bot_x.1 - bot_x.0) >= bb.width * 0.45;
    let has_left = left_y.1 > left_y.0 && (left_y.1 - left_y.0) >= bb.height * 0.45;
    let has_right = right_y.1 > right_y.0 && (right_y.1 - right_y.0) >= bb.height * 0.45;
    has_top && has_bot && has_left && has_right
}

// ---------------------------------------------------------------------------
// Phase 4.4: Title-block field format validators
// ---------------------------------------------------------------------------
fn validate_title_drawing_no<F, G>(
    val: &str,
    is_date_fn: F,
    is_boilerplate_fn: G,
) -> Option<&'static str>
where
    F: Fn(&str) -> bool,
    G: Fn(&str) -> bool,
{
    let t = val.trim();
    if t.is_empty() {
        return Some("empty");
    }
    if is_date_fn(t) {
        return Some("matches_date_format");
    }
    if is_boilerplate_fn(t) {
        return Some("sheet_count_boilerplate");
    }
    if t.chars().count() > 48 {
        return Some("too_long");
    }
    if !t.chars().any(|c| c.is_ascii_digit() || c.is_ascii_uppercase()) {
        return Some("no_identifier_alnum");
    }
    None
}

fn parse_english_month_token(tok: &str) -> Option<u32> {
    let clean = tok.trim_matches(|c: char| matches!(c, '.' | ',')).to_ascii_uppercase();
    match clean.as_str() {
        "JAN" | "JANUARY" => Some(1),
        "FEB" | "FEBRUARY" => Some(2),
        "MAR" | "MARCH" => Some(3),
        "APR" | "APRIL" => Some(4),
        "MAY" => Some(5),
        "JUN" | "JUNE" => Some(6),
        "JUL" | "JULY" => Some(7),
        "AUG" | "AUGUST" => Some(8),
        "SEP" | "SEPT" | "SEPTEMBER" => Some(9),
        "OCT" | "OCTOBER" => Some(10),
        "NOV" | "NOVEMBER" => Some(11),
        "DEC" | "DECEMBER" => Some(12),
        _ => None,
    }
}

/// Strict calendar-date predicate (used to prevent dates from being accepted into `drawing_no`).
/// Matches CJK dates (`2022年9月12日`), 4-digit-year numeric dates (`2022.09.12`, `2022-09`,
/// `20220912`), and standard English month + 4-digit-year dates (`12 Sep 2022`, `10-DEC-2026`,
/// `Sep 12, 2022`). Never falsely classifies dotted/dashed drawing numbers (`11-19`, `7.5.2-2`,
/// `8.2.2-7`, `DEC-01`).
pub(crate) fn is_strict_calendar_date(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    // 1. Explicit CJK date forms: "2022年9月12日", "2022年9月", "22年9月"
    if trimmed.contains('年')
        && (trimmed.contains('月')
            || trimmed.contains('日')
            || trimmed.chars().filter(|c| c.is_ascii_digit()).count() >= 4)
    {
        return true;
    }
    // 2. Compact 8-digit ISO basic YYYYMMDD (e.g. "20220912")
    if trimmed.len() == 8 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        if let (Ok(y), Ok(m), Ok(d)) = (
            trimmed[0..4].parse::<u32>(),
            trimmed[4..6].parse::<u32>(),
            trimmed[6..8].parse::<u32>(),
        ) {
            if (1950..=2099).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) {
                return true;
            }
        }
    }
    let parts: Vec<&str> = trimmed
        .split(|c: char| matches!(c, '.' | '-' | '/' | ' ' | ',' | '—' | '–'))
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() == 2 || parts.len() == 3 {
        // 3. Pure-numeric with 4-digit year 1950..=2099
        if parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
            let nums: Vec<(usize, u32)> = parts
                .iter()
                .filter_map(|p| p.parse::<u32>().ok().map(|v| (p.len(), v)))
                .collect();
            if nums.len() == parts.len() {
                if let Some(yi) = nums.iter().position(|&(len, v)| len == 4 && (1950..=2099).contains(&v)) {
                    let others: Vec<u32> = nums
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| i != yi)
                        .map(|(_, &(_, v))| v)
                        .collect();
                    if others.len() == 1 {
                        return (1..=12).contains(&others[0]);
                    }
                    if others.len() == 2 {
                        return ((1..=12).contains(&others[0]) && (1..=31).contains(&others[1]))
                            || ((1..=31).contains(&others[0]) && (1..=12).contains(&others[1]));
                    }
                }
            }
        }
        // 4. Standard English month name/abbr + 4-digit year ("12 Sep 2022", "10-DEC-2026", "Sep 2022")
        let mon_positions: Vec<usize> = parts
            .iter()
            .enumerate()
            .filter_map(|(i, p)| parse_english_month_token(p).map(|_| i))
            .collect();
        if mon_positions.len() == 1 {
            let mi = mon_positions[0];
            let rest: Vec<&str> = parts
                .iter()
                .enumerate()
                .filter(|&(i, _)| i != mi)
                .map(|(_, &p)| p)
                .collect();
            if rest.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
                let rnums: Vec<(usize, u32)> = rest
                    .iter()
                    .filter_map(|p| p.parse::<u32>().ok().map(|v| (p.len(), v)))
                    .collect();
                if rnums.len() == rest.len() {
                    if let Some(yi) = rnums.iter().position(|&(len, v)| len == 4 && (1950..=2099).contains(&v)) {
                        if rnums.len() == 1 {
                            return true;
                        }
                        let day = rnums[1 - yi];
                        return day.0 <= 2 && (1..=31).contains(&day.1);
                    }
                }
            }
        }
    }
    false
}

/// Permissive date-field validator (used strictly for validating cells already labeled `DATE`/`日期`).
/// Accepts every format in [`is_strict_calendar_date`] PLUS standard 2-digit-year dates
/// (`"22.09.12"`, `"22-09-12"`, `"09/12/22"`, `"12-Sep-22"`, `"Sep-22"`, `"22.09"`).
pub(crate) fn is_valid_date_field(s: &str) -> bool {
    if is_strict_calendar_date(s) {
        return true;
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    let parts: Vec<&str> = trimmed
        .split(|c: char| matches!(c, '.' | '-' | '/' | ' ' | ',' | '—' | '–'))
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() == 3 && parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
        let nums: Vec<(usize, u32)> = parts
            .iter()
            .filter_map(|p| p.parse::<u32>().ok().map(|v| (p.len(), v)))
            .collect();
        if nums.len() == 3 && nums.iter().all(|&(len, _)| len == 1 || len == 2) {
            // YY.MM.DD (e.g. "22.09.12")
            if nums[0].0 == 2 && (1..=12).contains(&nums[1].1) && (1..=31).contains(&nums[2].1) {
                return true;
            }
            // DD/MM/YY or MM/DD/YY (e.g. "09/12/22", "12/09/22")
            if nums[2].0 == 2
                && (((1..=12).contains(&nums[0].1) && (1..=31).contains(&nums[1].1))
                    || ((1..=31).contains(&nums[0].1) && (1..=12).contains(&nums[1].1)))
            {
                return true;
            }
        }
    } else if parts.len() == 2 && parts.iter().all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit())) {
        // Two-digit YY.MM (e.g. "22.09", "22-09") when explicitly in DATE field
        if let (Ok(a), Ok(b)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) {
            if (a <= 99 && (1..=12).contains(&b)) || ((1..=12).contains(&a) && b <= 99) {
                return true;
            }
        }
    }
    // English month name/abbr + 2-digit year ("12-Sep-22", "10 DEC 26", "Sep-22")
    if parts.len() == 2 || parts.len() == 3 {
        let mon_positions: Vec<usize> = parts
            .iter()
            .enumerate()
            .filter_map(|(i, p)| parse_english_month_token(p).map(|_| i))
            .collect();
        if mon_positions.len() == 1 {
            let mi = mon_positions[0];
            let rest: Vec<&str> = parts
                .iter()
                .enumerate()
                .filter(|&(i, _)| i != mi)
                .map(|(_, &p)| p)
                .collect();
            if rest.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
                let rnums: Vec<(usize, u32)> = rest
                    .iter()
                    .filter_map(|p| p.parse::<u32>().ok().map(|v| (p.len(), v)))
                    .collect();
                if rnums.len() == rest.len() {
                    if rnums.len() == 1 && rnums[0].0 == 2 {
                        return true;
                    }
                    if rnums.len() == 2 {
                        let ok0 = rnums[0].0 <= 2 && (1..=31).contains(&rnums[0].1) && rnums[1].0 == 2;
                        let ok1 = rnums[1].0 <= 2 && (1..=31).contains(&rnums[1].1) && rnums[0].0 == 2;
                        if ok0 || ok1 {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

fn validate_title_scale(val: &str) -> Option<&'static str> {
    let t = val.trim();
    if t.is_empty() {
        return Some("empty");
    }
    let compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    let cu = compact.to_ascii_uppercase();
    let stripped = cu.trim_matches(|c| matches!(c, '(' | ')' | '（' | '）' | '[' | ']' | '【' | '】'));
    // Standard non-numeric scale phrases (bilingual ZH + EN).
    // Strictly whole-cell exact match ONLY — NEVER `.contains()`, so stray words/names
    // like "TINA", "MANAGER", "DRAINAGE", or "无锡..." cannot bypass validation.
    const VALID_NON_NUMERIC: &[&str] = &[
        "见图", "见各图", "见图示", "见详图", "示意", "示意图", "无比例", "不按比例", "图上注明",
        "按图", "无", "NTS", "N.T.S.", "N.T.S", "NOTTOSCALE", "NONE", "ASSHOWN", "VARIES",
        "FULL", "FULLSIZE", "SEEDWG", "SEEDRAWING", "SEEPLAN", "NA", "N/A",
    ];
    if VALID_NON_NUMERIC.iter().any(|&p| stripped == p) {
        return None;
    }
    // Numeric scale ratio: `digit [:：/] digit` (e.g. `1:100`, `2:1`, `1/50`, `1:100,1:200`)
    let chars: Vec<char> = compact.chars().collect();
    for i in 1..chars.len().saturating_sub(1) {
        if matches!(chars[i], ':' | '：' | '/')
            && chars[i - 1].is_ascii_digit()
            && chars[i + 1].is_ascii_digit()
        {
            return None;
        }
    }
    Some("invalid_scale_format")
}

// ---------------------------------------------------------------------------
// Core inspect & stats implementations
// ---------------------------------------------------------------------------
pub fn inspect_impl(path_str: &str, layout_arg: &str, auto_rotate: bool) -> Result<InspectOutput, String> {
    let cached = load_cad_doc_cached(path_str)?;
    inspect_doc_rs(path_str, &cached.doc, cached.probe.clone(), layout_arg, auto_rotate)
}

fn count_block_limits_rec(
    doc: &CadDocument,
    block_name: &str,
    layer_states: &HashMap<String, LayerState>,
    depth: usize,
    stack: &mut Vec<String>,
) -> (usize, usize) {
    match check_block_expand(depth, block_name, stack) {
        BlockExpandGuard::DepthExceeded => return (1, 0),
        BlockExpandGuard::CycleDetected => return (0, 1),
        BlockExpandGuard::EmptyName => return (0, 0),
        BlockExpandGuard::Allow => {}
    }
    let Some(br) = doc.block_records.get(block_name) else {
        return (0, 0);
    };
    stack.push(block_name.to_string());
    let mut trunc = 0usize;
    let mut cycles = 0usize;
    for &h in &br.entity_handles {
        let Some(e) = doc.get_entity(h) else {
            continue;
        };
        if !entity_is_visible(e, layer_states) {
            continue;
        }
        if let EntityType::Insert(ins) = e {
            let (t, c) = count_block_limits_rec(
                doc,
                &ins.block_name,
                layer_states,
                depth + 1,
                stack,
            );
            trunc += t;
            cycles += c;
        }
    }
    stack.pop();
    (trunc, cycles)
}

fn count_block_limits(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
) -> (usize, usize) {
    let mut stack = Vec::with_capacity(MAX_BLOCK_DEPTH + 1);
    let mut trunc = 0usize;
    let mut cycles = 0usize;
    for &e in ents {
        if let EntityType::Insert(ins) = e {
            let (t, c) = count_block_limits_rec(doc, &ins.block_name, layer_states, 0, &mut stack);
            trunc += t;
            cycles += c;
        }
    }
    (trunc, cycles)
}

/// Inspect an already-loaded [`CadDocument`] without inserting it into [`CORE_DOC_CACHE`].
pub fn inspect_doc_rs(
    path_str: &str,
    doc: &CadDocument,
    probe: ProbeInfo,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<InspectOutput, String> {
    let path = Path::new(path_str);
    let layer_states = build_layer_states(doc);
    let text_styles = build_text_style_map(doc);
    let text_style_fonts = render::build_text_style_font_map(doc);
    let xclip_map = XClipMap::from_doc(doc);
    let (raw_layout, _br_h, ents, layouts) = resolve_active_layout(doc, layout_arg, &layer_states)?;
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let blk_bboxes = compute_block_bboxes_with_xclip(doc, &layer_states, Some(&xclip_map));

    let mut visible_entities = 0usize;
    let mut proxy_fallback_extracted_count = 0usize;
    let mut unextracted_proxy_count = 0usize;
    let mut entity_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut layers_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut aci_counts: BTreeMap<u16, usize> = BTreeMap::new();
    let mut texts: Vec<TextItem> = Vec::new();
    let mut dims: Vec<DimItem> = Vec::new();
    let mut native_tables: Vec<NativeTableItem> = Vec::new();
    let mut has_3d: BTreeMap<String, usize> = BTreeMap::new();
    let mut warning_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut warning_samples: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut boxes: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(ents.len());
    let mut entity_rows: Vec<(String, String, String, u16, f64, f64, f64, f64)> =
        Vec::with_capacity(ents.len());
    let mut geom_anchors: Vec<GeomAnchorEntry> = Vec::with_capacity(ents.len().min(8192));
    let mut referenced_styles: HashSet<String> = HashSet::new();

    #[inline]
    fn affine_mul(lhs: [f64; 6], rhs: [f64; 6]) -> [f64; 6] {
        [
            lhs[0] * rhs[0] + lhs[1] * rhs[2],
            lhs[0] * rhs[1] + lhs[1] * rhs[3],
            lhs[2] * rhs[0] + lhs[3] * rhs[2],
            lhs[2] * rhs[1] + lhs[3] * rhs[3],
            lhs[0] * rhs[4] + lhs[1] * rhs[5] + lhs[4],
            lhs[2] * rhs[4] + lhs[3] * rhs[5] + lhs[5],
        ]
    }

    #[inline]
    fn affine_apply(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
        (m[0] * x + m[1] * y + m[4], m[2] * x + m[3] * y + m[5])
    }

    #[inline]
    fn affine_scale_est(m: [f64; 6]) -> f64 {
        0.5 * (m[0].hypot(m[2]) + m[1].hypot(m[3]))
    }

    fn insert_cell_affine(
        ins: &acadrust::entities::Insert,
        bp: (f64, f64),
        row: usize,
        col: usize,
    ) -> [f64; 6] {
        let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
        let gcr = ins.rotation.cos();
        let gsr = ins.rotation.sin();
        let gx = (col as f64) * ins.column_spacing;
        let gy = (row as f64) * ins.row_spacing;
        let ix = mir * (ins.insert_point.x + gx * gcr - gy * gsr);
        let iy = ins.insert_point.y + gx * gsr + gy * gcr;
        let sx = mir * ins.x_scale();
        let sy = ins.y_scale();
        let eff_rot = mir * ins.rotation;
        let cr = eff_rot.cos();
        let sr = eff_rot.sin();
        let la = cr * sx;
        let lb = -sr * sy;
        let lc = sr * sx;
        let ld = cr * sy;
        let ltx = ix - (la * bp.0 + lb * bp.1);
        let lty = iy - (lc * bp.0 + ld * bp.1);
        [la, lb, lc, ld, ltx, lty]
    }

    fn style_font_name<'a>(
        text_style_fonts: &'a HashMap<String, (String, String)>,
        style: &str,
    ) -> &'a str {
        text_style_fonts
            .get(&style.to_ascii_lowercase())
            .map(|(p, b)| if !p.is_empty() { p.as_str() } else { b.as_str() })
            .unwrap_or("")
    }

    fn eff_entity_layer<'a>(
        c_layer: &'a str,
        parent_layer: &'a str,
        depth: usize,
    ) -> &'a str {
        if depth > 0 && (c_layer.is_empty() || c_layer == "0") && !parent_layer.is_empty() {
            parent_layer
        } else {
            c_layer
        }
    }

    fn eff_entity_visible(
        e: &EntityType,
        eff_layer: &str,
        layer_states: &HashMap<String, LayerState>,
    ) -> bool {
        if e.common().invisible {
            return false;
        }
        layer_states
            .get(&eff_layer.to_ascii_lowercase())
            .map(|ls| ls.visible)
            .unwrap_or(true)
    }

    fn eff_entity_aci(
        e: &EntityType,
        eff_layer: &str,
        layer_states: &HashMap<String, LayerState>,
        parent_aci: u16,
    ) -> u16 {
        match e.common().color {
            Color::ByLayer => layer_states
                .get(&eff_layer.to_ascii_lowercase())
                .map(|ls| ls.aci)
                .unwrap_or(7),
            Color::ByBlock => parent_aci,
            c => c.index().unwrap_or(7),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_table_entity(
        doc: &CadDocument,
        e: &EntityType,
        tb: &acadrust::entities::Table,
        ly: &str,
        aci: u16,
        mat: [f64; 6],
        blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
        xclip_map: &XClipMap,
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        space_tag: Option<&str>,
        out_texts: &mut Vec<TextItem>,
        out_tables: &mut Vec<NativeTableItem>,
    ) {
        let r2 = |v: f64| (v * 100.0).round() / 100.0;
        let handle_str = Some(format!("{:X}", tb.common.handle.value()));
        let raw_bb = entity_bbox_rotated_indexed(doc, e, blk_bboxes, Some(xclip_map), 1.0, 0.0, false)
            .unwrap_or((tb.insertion_point.x, tb.insertion_point.y, tb.insertion_point.x, tb.insertion_point.y));
        let bb = {
            let corners = [
                affine_apply(mat, raw_bb.0, raw_bb.1),
                affine_apply(mat, raw_bb.2, raw_bb.1),
                affine_apply(mat, raw_bb.2, raw_bb.3),
                affine_apply(mat, raw_bb.0, raw_bb.3),
            ];
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (wx, wy) in corners {
                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                xmin = xmin.min(rx);
                ymin = ymin.min(ry);
                xmax = xmax.max(rx);
                ymax = ymax.max(ry);
            }
            if is_finite_box((xmin, ymin, xmax, ymax)) {
                (xmin, ymin, xmax, ymax)
            } else {
                (0.0, 0.0, 0.0, 0.0)
            }
        };

        let mut cell_count = 0usize;
        let n_rows = tb.rows.len().max(1) as f64;
        let mut blk_texts: Vec<(f64, f64, String)> = Vec::new();
        if !tb.block_name.is_empty() {
            if let Some(tbr) = doc.block_records.get(&tb.block_name) {
                for &bh in &tbr.entity_handles {
                    if let Some(be) = doc.get_entity(bh) {
                        match be {
                            EntityType::MText(m) => {
                                let s = strip_mtext_formatting(&m.value).replace('\n', " ").trim().to_string();
                                if !s.is_empty() {
                                    let (wx, wy) = affine_apply(
                                        mat,
                                        tb.insertion_point.x + m.insertion_point.x,
                                        tb.insertion_point.y + m.insertion_point.y,
                                    );
                                    let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                                    blk_texts.push((rx, ry, s));
                                }
                            }
                            EntityType::Text(t) => {
                                let s = decode_cad_text_rs(&t.value).trim().to_string();
                                if !s.is_empty() {
                                    let (wx, wy) = affine_apply(
                                        mat,
                                        tb.insertion_point.x + t.insertion_point.x,
                                        tb.insertion_point.y + t.insertion_point.y,
                                    );
                                    let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                                    blk_texts.push((rx, ry, s));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        let mut seen_cell_texts: HashSet<String> = HashSet::new();
        let n_rows_usize = tb.rows.len();
        let n_cols_usize = tb
            .rows
            .iter()
            .map(|r| r.cells.len())
            .max()
            .unwrap_or(0)
            .max(tb.columns.len());
        let mut grid_2d: Vec<Vec<String>> = vec![vec![String::new(); n_cols_usize]; n_rows_usize];
        let mut cells_meta: Vec<GridCellItem> = Vec::new();
        let merged_layout = hatch_table::MergedTableLayout::from_table(tb);

        for (r_idx, row) in tb.rows.iter().enumerate() {
            let n_cols = row.cells.len().max(1) as f64;
            for (c_idx, cell) in row.cells.iter().enumerate() {
                let ctxt = resolve_table_cell_text(doc, cell);
                if !ctxt.is_empty() {
                    cell_count += 1;
                    seen_cell_texts.insert(ctxt.clone());
                    if r_idx < n_rows_usize && c_idx < n_cols_usize {
                        grid_2d[r_idx][c_idx] = ctxt.clone();
                    }
                    let cx = bb.0 + (bb.2 - bb.0) * ((c_idx as f64 + 0.5) / n_cols);
                    let cy = bb.3 - (bb.3 - bb.1) * ((r_idx as f64 + 0.5) / n_rows);
                    out_texts.push(TextItem {
                        x: r2(cx),
                        y: r2(cy),
                        cx,
                        cy,
                        text: ctxt,
                        etype: "ACAD_TABLE_CELL".to_string(),
                        layer: ly.to_string(),
                        aci,
                        height: 0.0,
                        handle: handle_str.clone(),
                    });
                }
            }
        }
        if let Some(ref ml) = merged_layout {
            for r_idx in 0..n_rows_usize {
                for c_idx in 0..n_cols_usize {
                    if let Some((r0, c0, rowspan, colspan)) = ml.anchor_span(r_idx, c_idx) {
                        let txt = grid_2d[r0][c0].clone();
                        if !txt.is_empty() {
                            cells_meta.push(GridCellItem {
                                r0,
                                c0,
                                rowspan,
                                colspan,
                                text: txt.clone(),
                                area_ratio: ((rowspan * colspan) as f64)
                                    / ((n_rows_usize * n_cols_usize).max(1) as f64),
                            });
                            if rowspan > 1 || colspan > 1 {
                                let r_end = (r0 + rowspan).min(n_rows_usize);
                                let c_end = (c0 + colspan).min(n_cols_usize);
                                for row_cells in grid_2d.iter_mut().take(r_end).skip(r0) {
                                    for cell in row_cells.iter_mut().take(c_end).skip(c0) {
                                        if cell.is_empty() {
                                            *cell = txt.clone();
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            for r_idx in 0..n_rows_usize {
                for c_idx in 0..n_cols_usize {
                    let txt = &grid_2d[r_idx][c_idx];
                    if !txt.is_empty() {
                        cells_meta.push(GridCellItem {
                            r0: r_idx,
                            c0: c_idx,
                            rowspan: 1,
                            colspan: 1,
                            text: txt.clone(),
                            area_ratio: 1.0 / ((n_rows_usize * n_cols_usize).max(1) as f64),
                        });
                    }
                }
            }
        }

        // Build rows_out AFTER merged-cell inheritance so rows matches grid!
        let mut rows_out: Vec<String> = grid_2d
            .iter()
            .filter_map(|r| {
                let non_empty: Vec<&str> = r.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
                if non_empty.is_empty() {
                    None
                } else {
                    Some(
                        r.iter()
                            .map(|s| s.trim())
                            .collect::<Vec<_>>()
                            .join("  |  ")
                            .trim_end_matches(|c| c == ' ' || c == '|')
                            .trim()
                            .to_string(),
                    )
                }
            })
            .filter(|s| !s.is_empty())
            .collect();

        let mut extra_formula_vals = Vec::new();
        for (bx, by, btxt) in blk_texts {
            if !seen_cell_texts.contains(&btxt) {
                seen_cell_texts.insert(btxt.clone());
                cell_count += 1;
                out_texts.push(TextItem {
                    x: r2(bx),
                    y: r2(by),
                    cx: bx,
                    cy: by,
                    text: btxt.clone(),
                    etype: "ACAD_TABLE_FIELD".to_string(),
                    layer: ly.to_string(),
                    aci,
                    height: 0.0,
                    handle: handle_str.clone(),
                });
                extra_formula_vals.push(btxt);
            }
        }
        for &fh in &tb.field_handles {
            let ftxt = resolve_field_object_text(doc, fh, 0).replace('\n', " ").trim().to_string();
            if !ftxt.is_empty() && !seen_cell_texts.contains(&ftxt) {
                seen_cell_texts.insert(ftxt.clone());
                cell_count += 1;
                let fcx = 0.5 * (bb.0 + bb.2);
                let fcy = 0.5 * (bb.1 + bb.3);
                out_texts.push(TextItem {
                    x: r2(fcx),
                    y: r2(fcy),
                    cx: fcx,
                    cy: fcy,
                    text: ftxt.clone(),
                    etype: "ACAD_TABLE_FIELD".to_string(),
                    layer: ly.to_string(),
                    aci,
                    height: 0.0,
                    handle: handle_str.clone(),
                });
                extra_formula_vals.push(ftxt);
            }
        }
        if !extra_formula_vals.is_empty() {
            rows_out.push(format!("[formula_cells] {}", extra_formula_vals.join("  |  ")));
        }
        if !rows_out.is_empty() {
            let first_row_title = grid_2d.first().and_then(|r| {
                let non_empty: Vec<&str> = r.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
                if !non_empty.is_empty()
                    && non_empty.iter().all(|&s| s == non_empty[0])
                    && non_empty[0].chars().count() >= 3
                {
                    Some(non_empty[0].to_string())
                } else {
                    None
                }
            });
            out_tables.push(NativeTableItem {
                source: "acad_table",
                layer: ly.to_string(),
                table_title: first_row_title,
                bbox: [r2(bb.0), r2(bb.1), r2(bb.2), r2(bb.3)],
                row_count: n_rows_usize,
                col_count: n_cols_usize,
                cell_count,
                rows: rows_out,
                grid: grid_2d,
                cells: cells_meta,
                handle: handle_str,
                space: space_tag.map(str::to_string),
            });
        }
    }

    // Recursive helper for nested INSERT text + DIMENSION + TABLE + MULTILEADER + TOLERANCE extraction
    #[allow(clippy::too_many_arguments)]
    fn collect_block_annotations(
        doc: &CadDocument,
        bname: &str,
        layer_states: &HashMap<String, LayerState>,
        text_styles: &HashMap<String, (f64, f64)>,
        text_style_fonts: &HashMap<String, (String, String)>,
        blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
        xclip_map: &XClipMap,
        parent_mat: [f64; 6],
        parent_layer: &str,
        parent_aci: u16,
        clip_wcs: Option<(f64, f64, f64, f64)>,
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        depth: usize,
        stack: &mut Vec<String>,
        space_tag: Option<&str>,
        referenced_styles: &mut HashSet<String>,
        out_texts: &mut Vec<TextItem>,
        out_dims: &mut Vec<DimItem>,
        out_tables: &mut Vec<NativeTableItem>,
        out_anchors: &mut Option<&mut Vec<GeomAnchorEntry>>,
    ) {
        if depth > MAX_BLOCK_DEPTH
            || bname.is_empty()
            || stack.iter().any(|s| s.eq_ignore_ascii_case(bname))
        {
            return;
        }
        let Some(br) = doc.block_records.get(bname) else {
            return;
        };
        let r2 = |v: f64| (v * 100.0).round() / 100.0;
        let sc = affine_scale_est(parent_mat);
        let in_clip = |wx: f64, wy: f64| -> bool {
            match clip_wcs {
                Some((cx0, cy0, cx1, cy1)) => wx >= cx0 && wx <= cx1 && wy >= cy0 && wy <= cy1,
                None => true,
            }
        };
        stack.push(bname.to_string());
        for h in &br.entity_handles {
            let Some(be) = doc.get_entity(*h) else {
                continue;
            };
            let eff_ly = eff_entity_layer(&be.common().layer, parent_layer, depth);
            if !eff_entity_visible(be, eff_ly, layer_states) {
                continue;
            }
            let ly = eff_ly.to_string();
            let aci = eff_entity_aci(be, eff_ly, layer_states, parent_aci);
            let h_hex = Some(format!("{:X}", be.common().handle.value()));
            match be {
                EntityType::Text(t) => {
                    referenced_styles.insert(t.style.to_ascii_lowercase());
                    let txt = decode_cad_text_with_font_rs(&t.value, style_font_name(text_style_fonts, &t.style))
                        .trim()
                        .to_string();
                    if !txt.is_empty() {
                        let (ox, oy) = text_anchor_ocs(t);
                        let (wx, wy) = affine_apply(parent_mat, ox, oy);
                        if !in_clip(wx, wy) {
                            continue;
                        }
                        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                        let (cox, coy) = text_entity_visual_center_ocs(t, &txt, text_styles);
                        let (cwx, cwy) = affine_apply(parent_mat, cox, coy);
                        let (rcx, rcy) = if do_rot { rot_xy(cwx, cwy, cos_a, sin_a) } else { (cwx, cwy) };
                        out_texts.push(TextItem {
                            x: r2(rx),
                            y: r2(ry),
                            cx: rcx,
                            cy: rcy,
                            text: txt,
                            etype: "TEXT".to_string(),
                            layer: ly,
                            aci,
                            height: r2(t.height * sc),
                            handle: h_hex,
                        });
                    }
                }
                EntityType::MText(m) => {
                    referenced_styles.insert(m.style.to_ascii_lowercase());
                    let txt = strip_mtext_formatting_with_font(&m.value, style_font_name(text_style_fonts, &m.style));
                    if !txt.is_empty() {
                        let (wx, wy) = affine_apply(parent_mat, m.insertion_point.x, m.insertion_point.y);
                        if !in_clip(wx, wy) {
                            continue;
                        }
                        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                        let (cox, coy) = mtext_entity_visual_center_wcs(m, &txt, text_styles);
                        let (cwx, cwy) = affine_apply(parent_mat, cox, coy);
                        let (rcx, rcy) = if do_rot { rot_xy(cwx, cwy, cos_a, sin_a) } else { (cwx, cwy) };
                        out_texts.push(TextItem {
                            x: r2(rx),
                            y: r2(ry),
                            cx: rcx,
                            cy: rcy,
                            text: txt,
                            etype: "MTEXT".to_string(),
                            layer: ly,
                            aci,
                            height: r2(m.height * sc),
                            handle: h_hex,
                        });
                    }
                }
                EntityType::AttributeEntity(att) => {
                    if !att.flags.invisible {
                        referenced_styles.insert(att.text_style.to_ascii_lowercase());
                        let txt = decode_cad_text_with_font_rs(
                            &att.value,
                            style_font_name(text_style_fonts, &att.text_style),
                        )
                        .trim()
                        .to_string();
                        if !txt.is_empty() {
                            let (ox, oy) = ocs_xy(att.normal.z, att.insertion_point.x, att.insertion_point.y);
                            let (wx, wy) = affine_apply(parent_mat, ox, oy);
                            if in_clip(wx, wy) {
                                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                                out_texts.push(TextItem {
                                    x: r2(rx),
                                    y: r2(ry),
                                    cx: rx,
                                    cy: ry,
                                    text: txt,
                                    etype: "ATTRIB".to_string(),
                                    layer: ly,
                                    aci,
                                    height: r2(att.height * sc),
                                    handle: h_hex,
                                });
                            }
                        }
                    }
                }
                EntityType::MultiLeader(ml) => {
                    let txt = strip_mtext_formatting(&ml.context.text_string);
                    if !txt.is_empty() {
                        let pt = ml.context.text_location;
                        let (wx, wy) = affine_apply(parent_mat, pt.x, pt.y);
                        if in_clip(wx, wy) {
                            let h_w = ml.context.text_height.abs() * sc;
                            let est_w = estimate_cad_text_width(&txt, h_w.max(1e-3), 0.78);
                            let left_dir = ml.context.leader_roots.iter().any(|r| r.direction.x < -0.5);
                            let right_dir = ml.context.leader_roots.iter().any(|r| r.direction.x > 0.5);
                            let cx_ocs = if left_dir && !right_dir {
                                pt.x - 0.5 * est_w / sc.max(1e-9)
                            } else {
                                pt.x + 0.5 * est_w / sc.max(1e-9)
                            };
                            let (cwx, cwy) = affine_apply(parent_mat, cx_ocs, pt.y);
                            let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                            let (rcx, rcy) = if do_rot { rot_xy(cwx, cwy, cos_a, sin_a) } else { (cwx, cwy) };
                            out_texts.push(TextItem {
                                x: r2(rx),
                                y: r2(ry),
                                cx: rcx,
                                cy: rcy,
                                text: txt,
                                etype: "MULTILEADER".to_string(),
                                layer: ly,
                                aci,
                                height: r2(ml.context.text_height * sc),
                                handle: h_hex,
                            });
                        }
                    }
                }
                EntityType::Tolerance(tol) => {
                    let txt = strip_mtext_formatting(&tol.text);
                    if !txt.is_empty() {
                        let (wx, wy) = affine_apply(parent_mat, tol.insertion_point.x, tol.insertion_point.y);
                        if in_clip(wx, wy) {
                            let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                            out_texts.push(TextItem {
                                x: r2(rx),
                                y: r2(ry),
                                cx: rx,
                                cy: ry,
                                text: txt,
                                etype: "TOLERANCE".to_string(),
                                layer: ly,
                                aci,
                                height: 0.0,
                                handle: h_hex,
                            });
                        }
                    }
                }
                EntityType::Table(tb) => {
                    extract_table_entity(
                        doc,
                        be,
                        tb,
                        &ly,
                        aci,
                        parent_mat,
                        blk_bboxes,
                        xclip_map,
                        do_rot,
                        cos_a,
                        sin_a,
                        space_tag,
                        out_texts,
                        out_tables,
                    );
                }
                EntityType::Dimension(d) => {
                    let base = d.base();
                    let (wx, wy) = affine_apply(parent_mat, base.text_middle_point.x, base.text_middle_point.y);
                    if in_clip(wx, wy) {
                        if let Some(item) = build_dim_item_rs(
                            doc,
                            d,
                            parent_mat,
                            sc,
                            do_rot,
                            cos_a,
                            sin_a,
                            ly,
                            aci,
                            h_hex,
                        ) {
                            out_dims.push(item);
                        }
                    }
                }
                EntityType::Line(_)
                | EntityType::LwPolyline(_)
                | EntityType::Polyline2D(_)
                | EntityType::Circle(_)
                | EntityType::Arc(_) => {
                    if let Some(ref mut anchors_vec) = *out_anchors {
                        if let Some(ref h) = h_hex {
                            push_geom_anchors_for_entity(
                                be,
                                h,
                                &ly,
                                parent_mat,
                                do_rot,
                                cos_a,
                                sin_a,
                                anchors_vec,
                            );
                        }
                    }
                }
                EntityType::Insert(sub) => {
                    let sub_bp = doc
                        .block_records
                        .get(&sub.block_name)
                        .map(|sbr| (sbr.base_point.x, sbr.base_point.y))
                        .unwrap_or((0.0, 0.0));
                    let sub_clip = resolve_insert_xclip_wcs_indexed(doc, xclip_map, sub).map(|(cx0, cy0, cx1, cy1)| {
                        let corners = [
                            affine_apply(parent_mat, cx0, cy0),
                            affine_apply(parent_mat, cx1, cy0),
                            affine_apply(parent_mat, cx1, cy1),
                            affine_apply(parent_mat, cx0, cy1),
                        ];
                        let mut x0 = f64::INFINITY;
                        let mut y0 = f64::INFINITY;
                        let mut x1 = f64::NEG_INFINITY;
                        let mut y1 = f64::NEG_INFINITY;
                        for (wx, wy) in corners {
                            x0 = x0.min(wx);
                            y0 = y0.min(wy);
                            x1 = x1.max(wx);
                            y1 = y1.max(wy);
                        }
                        (x0, y0, x1, y1)
                    });
                    let next_clip = match (clip_wcs, sub_clip) {
                        (Some(a), Some(b)) => Some((a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3))),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    let rows = (sub.row_count.max(1) as usize).min(200);
                    let cols = (sub.column_count.max(1) as usize).min(200);
                    for r in 0..rows {
                        for c in 0..cols {
                            if r * cols + c >= 2500 {
                                break;
                            }
                            let cell_mat = insert_cell_affine(sub, sub_bp, r, c);
                            let next_mat = affine_mul(parent_mat, cell_mat);
                            collect_block_annotations(
                                doc,
                                &sub.block_name,
                                layer_states,
                                text_styles,
                                text_style_fonts,
                                blk_bboxes,
                                xclip_map,
                                next_mat,
                                &ly,
                                aci,
                                next_clip,
                                do_rot,
                                cos_a,
                                sin_a,
                                depth + 1,
                                stack,
                                space_tag,
                                referenced_styles,
                                out_texts,
                                out_dims,
                                out_tables,
                                out_anchors,
                            );
                        }
                    }
                }
                EntityType::Unknown(_) | EntityType::Extended(_) => {
                    if crate::protocol::decode_single_tarch_dxf_entity(be).is_none() {
                        if let Some(pf) = crate::fidelity_ext::extract_proxy_fallback(be) {
                            if !pf.is_placeholder {
                                let p_etype = proxy_text_etype(&pf.class_name);
                                for (tx, ty, th, raw_txt) in pf.texts {
                                    let txt = strip_mtext_formatting(&raw_txt);
                                    if txt.is_empty() {
                                        continue;
                                    }
                                    let (wx, wy) = affine_apply(parent_mat, tx, ty);
                                    if !wx.is_finite() || !wy.is_finite() || !in_clip(wx, wy) {
                                        continue;
                                    }
                                    let (rx, ry) = if do_rot {
                                        rot_xy(wx, wy, cos_a, sin_a)
                                    } else {
                                        (wx, wy)
                                    };
                                    out_texts.push(TextItem {
                                        x: r2(rx),
                                        y: r2(ry),
                                        cx: rx,
                                        cy: ry,
                                        text: txt,
                                        etype: p_etype.to_string(),
                                        layer: ly.clone(),
                                        aci,
                                        height: r2((th * sc).abs()),
                                        handle: h_hex.clone(),
                                    });
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        stack.pop();
    }

    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let mut blk_stack: Vec<String> = Vec::new();
    for &e in &ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        visible_entities += 1;
        let dt = dxftype_name(e);
        let ly = e.common().layer.clone();
        let aci = entity_aci_rs(e, &layer_states);
        let h_hex_str = format!("{:X}", e.common().handle.value());
        *entity_types.entry(dt.to_string()).or_insert(0) += 1;
        *layers_counts.entry(ly.clone()).or_insert(0) += 1;
        *aci_counts.entry(aci).or_insert(0) += 1;

        if let Some(eb) = entity_bbox_rotated_indexed(doc, e, &blk_bboxes, Some(&xclip_map), cos_a, sin_a, do_rot) {
            boxes.push(eb);
            entity_rows.push((h_hex_str.clone(), dt.to_string(), ly.clone(), aci, eb.0, eb.1, eb.2, eb.3));
        }

        match e {
            EntityType::Text(t) => {
                referenced_styles.insert(t.style.to_ascii_lowercase());
                let txt = decode_cad_text_with_font_rs(&t.value, style_font_name(&text_style_fonts, &t.style))
                    .trim()
                    .to_string();
                if !txt.is_empty() {
                    let (ox, oy) = text_anchor_ocs(t);
                    let (rx, ry) = if do_rot { rot_xy(ox, oy, cos_a, sin_a) } else { (ox, oy) };
                    let (cox, coy) = text_entity_visual_center_ocs(t, &txt, &text_styles);
                    let (rcx, rcy) = if do_rot { rot_xy(cox, coy, cos_a, sin_a) } else { (cox, coy) };
                    texts.push(TextItem {
                        x: r2(rx),
                        y: r2(ry),
                        cx: rcx,
                        cy: rcy,
                        text: txt,
                        etype: "TEXT".to_string(),
                        layer: ly,
                        aci,
                        height: r2(t.height),
                        handle: Some(h_hex_str),
                    });
                }
            }
            EntityType::MText(m) => {
                referenced_styles.insert(m.style.to_ascii_lowercase());
                let txt = strip_mtext_formatting_with_font(&m.value, style_font_name(&text_style_fonts, &m.style));
                if !txt.is_empty() {
                    let (rx, ry) = if do_rot {
                        rot_xy(m.insertion_point.x, m.insertion_point.y, cos_a, sin_a)
                    } else {
                        (m.insertion_point.x, m.insertion_point.y)
                    };
                    let (cox, coy) = mtext_entity_visual_center_wcs(m, &txt, &text_styles);
                    let (rcx, rcy) = if do_rot { rot_xy(cox, coy, cos_a, sin_a) } else { (cox, coy) };
                    texts.push(TextItem {
                        x: r2(rx),
                        y: r2(ry),
                        cx: rcx,
                        cy: rcy,
                        text: txt,
                        etype: "MTEXT".to_string(),
                        layer: ly,
                        aci,
                        height: r2(m.height),
                        handle: Some(h_hex_str),
                    });
                }
            }
            EntityType::MultiLeader(ml) => {
                let txt = strip_mtext_formatting(&ml.context.text_string);
                if !txt.is_empty() {
                    let pt = ml.context.text_location;
                    let est_w = estimate_cad_text_width(&txt, ml.context.text_height.abs().max(1e-3), 0.78);
                    let left_dir = ml.context.leader_roots.iter().any(|r| r.direction.x < -0.5);
                    let right_dir = ml.context.leader_roots.iter().any(|r| r.direction.x > 0.5);
                    let cx_ocs = if left_dir && !right_dir {
                        pt.x - 0.5 * est_w
                    } else {
                        pt.x + 0.5 * est_w
                    };
                    let (rx, ry) = if do_rot { rot_xy(pt.x, pt.y, cos_a, sin_a) } else { (pt.x, pt.y) };
                    let (rcx, rcy) = if do_rot { rot_xy(cx_ocs, pt.y, cos_a, sin_a) } else { (cx_ocs, pt.y) };
                    texts.push(TextItem {
                        x: r2(rx),
                        y: r2(ry),
                        cx: rcx,
                        cy: rcy,
                        text: txt,
                        etype: "MULTILEADER".to_string(),
                        layer: ly,
                        aci,
                        height: r2(ml.context.text_height),
                        handle: Some(h_hex_str),
                    });
                }
            }
            EntityType::Line(_)
            | EntityType::LwPolyline(_)
            | EntityType::Polyline2D(_)
            | EntityType::Circle(_)
            | EntityType::Arc(_) => {
                push_geom_anchors_for_entity(
                    e,
                    &h_hex_str,
                    &ly,
                    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    do_rot,
                    cos_a,
                    sin_a,
                    &mut geom_anchors,
                );
            }
            EntityType::Dimension(d) => {
                if let Some(item) = build_dim_item_rs(
                    doc,
                    d,
                    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    1.0,
                    do_rot,
                    cos_a,
                    sin_a,
                    ly,
                    aci,
                    Some(h_hex_str),
                ) {
                    dims.push(item);
                }
            }
            EntityType::Table(tb) => {
                extract_table_entity(
                    doc,
                    e,
                    tb,
                    &ly,
                    aci,
                    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    &blk_bboxes,
                    &xclip_map,
                    do_rot,
                    cos_a,
                    sin_a,
                    None,
                    &mut texts,
                    &mut native_tables,
                );
            }
            EntityType::Tolerance(tol) => {
                let txt = strip_mtext_formatting(&tol.text);
                if !txt.is_empty() {
                    let (rx, ry) = if do_rot {
                        rot_xy(tol.insertion_point.x, tol.insertion_point.y, cos_a, sin_a)
                    } else {
                        (tol.insertion_point.x, tol.insertion_point.y)
                    };
                    texts.push(TextItem {
                        x: r2(rx),
                        y: r2(ry),
                        cx: rx,
                        cy: ry,
                        text: txt,
                        etype: "TOLERANCE".to_string(),
                        layer: ly,
                        aci,
                        height: 0.0,
                        handle: Some(h_hex_str),
                    });
                }
            }
            EntityType::AttributeDefinition(attdef) => {
                // Uninstantiated ATTDEF templates are NOT physical drawing text; keep font style
                // tracking only (still queryable explicitly via `query --type ATTDEF`).
                if !attdef.flags.invisible {
                    referenced_styles.insert(attdef.text_style.to_ascii_lowercase());
                }
            }
            EntityType::Insert(ins) => {
                for att in &ins.attributes {
                    if att.flags.invisible {
                        continue;
                    }
                    referenced_styles.insert(att.text_style.to_ascii_lowercase());
                    let txt = decode_cad_text_with_font_rs(
                        &att.value,
                        style_font_name(&text_style_fonts, &att.text_style),
                    )
                    .trim()
                    .to_string();
                    if !txt.is_empty() {
                        let (ox, oy) = ocs_xy(att.normal.z, att.insertion_point.x, att.insertion_point.y);
                        let (rx, ry) = if do_rot { rot_xy(ox, oy, cos_a, sin_a) } else { (ox, oy) };
                        let att_h = if !att.common.handle.is_null() {
                            format!("{:X}", att.common.handle.value())
                        } else {
                            h_hex_str.clone()
                        };
                        texts.push(TextItem {
                            x: r2(rx),
                            y: r2(ry),
                            cx: rx,
                            cy: ry,
                            text: txt,
                            etype: "ATTRIB".to_string(),
                            layer: att.common.layer.clone(),
                            aci,
                            height: r2(att.height),
                            handle: Some(att_h),
                        });
                    }
                }
                let bp = doc
                    .block_records
                    .get(&ins.block_name)
                    .map(|br| (br.base_point.x, br.base_point.y))
                    .unwrap_or((0.0, 0.0));
                let clip = resolve_insert_xclip_wcs_indexed(doc, &xclip_map, ins);
                let rows = (ins.row_count.max(1) as usize).min(200);
                let cols = (ins.column_count.max(1) as usize).min(200);
                for r in 0..rows {
                    for c in 0..cols {
                        if r * cols + c >= 2500 {
                            break;
                        }
                        let mat = insert_cell_affine(ins, bp, r, c);
                        collect_block_annotations(
                            doc,
                            &ins.block_name,
                            &layer_states,
                            &text_styles,
                            &text_style_fonts,
                            &blk_bboxes,
                            &xclip_map,
                            mat,
                            &ly,
                            aci,
                            clip,
                            do_rot,
                            cos_a,
                            sin_a,
                            1,
                            &mut blk_stack,
                            None,
                            &mut referenced_styles,
                            &mut texts,
                            &mut dims,
                            &mut native_tables,
                            &mut Some(&mut geom_anchors),
                        );
                    }
                }
            }
            EntityType::RasterImage(img) => {
                *warning_counts.entry(dt.to_string()).or_insert(0) += 1;
                let samples = warning_samples.entry(dt.to_string()).or_default();
                if samples.len() < 5 {
                    let mut fname = img.file_path.trim().to_string();
                    if fname.is_empty() {
                        if let Some(dh) = img.definition_handle {
                            if let Some(ObjectType::ImageDefinition(def)) = doc.objects.get(&dh) {
                                fname = def.file_name.trim().to_string();
                            }
                        }
                    }
                    let label = if !fname.is_empty() {
                        format!("{} (layer={}, at=({:.1},{:.1}))", fname, ly, img.insertion_point.x, img.insertion_point.y)
                    } else {
                        format!("layer={}, at=({:.1},{:.1})", ly, img.insertion_point.x, img.insertion_point.y)
                    };
                    samples.push(label);
                }
            }
            EntityType::Ole2Frame(_) | EntityType::Underlay(_) | EntityType::Wipeout(_) => {
                *warning_counts.entry(dt.to_string()).or_insert(0) += 1;
                let samples = warning_samples.entry(dt.to_string()).or_default();
                if samples.len() < 5 {
                    if let Some(eb) = entity_bbox_rotated_indexed(doc, e, &blk_bboxes, Some(&xclip_map), cos_a, sin_a, do_rot) {
                        samples.push(format!("layer={}, at=({:.1},{:.1})", ly, 0.5 * (eb.0 + eb.2), 0.5 * (eb.1 + eb.3)));
                    } else {
                        samples.push(format!("layer={ly}"));
                    }
                }
            }
            EntityType::Solid3D(_)
            | EntityType::Face3D(_)
            | EntityType::Mesh(_)
            | EntityType::Surface(_)
            | EntityType::PolyfaceMesh(_)
            | EntityType::PolygonMesh(_) => {
                *has_3d.entry(dt.to_string()).or_insert(0) += 1;
            }
            EntityType::Unknown(_) | EntityType::Extended(_) => {
                let is_tarch = crate::protocol::decode_single_tarch_dxf_entity(e).is_some();
                if !is_tarch {
                    let is_opaque_proxy = match e {
                        EntityType::Unknown(_) => true,
                        EntityType::Extended(ext) => {
                            matches!(ext.data, acadrust::entities::ExtendedEntityData::Proxy(_))
                        }
                        _ => false,
                    };
                    if let Some(pf) = crate::fidelity_ext::extract_proxy_fallback(e) {
                        if !pf.is_placeholder && (!pf.texts.is_empty() || !pf.polylines.is_empty()) {
                            if is_opaque_proxy {
                                proxy_fallback_extracted_count += 1;
                            }
                            let p_etype = proxy_text_etype(&pf.class_name);
                            for (tx, ty, th, raw_txt) in pf.texts {
                                let txt = strip_mtext_formatting(&raw_txt);
                                if txt.is_empty() || !tx.is_finite() || !ty.is_finite() {
                                    continue;
                                }
                                let (rx, ry) = if do_rot {
                                    rot_xy(tx, ty, cos_a, sin_a)
                                } else {
                                    (tx, ty)
                                };
                                texts.push(TextItem {
                                    x: r2(rx),
                                    y: r2(ry),
                                    cx: rx,
                                    cy: ry,
                                    text: txt,
                                    etype: p_etype.to_string(),
                                    layer: ly.clone(),
                                    aci,
                                    height: r2(th.abs()),
                                    handle: Some(h_hex_str.clone()),
                                });
                            }
                        } else if is_opaque_proxy {
                            unextracted_proxy_count += 1;
                            let samples = warning_samples
                                .entry("ACAD_PROXY_UNEXTRACTED".to_string())
                                .or_default();
                            if samples.len() < 5 {
                                samples.push(format!("{} (layer={}, handle={})", pf.class_name, ly, h_hex_str));
                            }
                        }
                    } else if is_opaque_proxy {
                        unextracted_proxy_count += 1;
                        let samples = warning_samples
                            .entry("ACAD_PROXY_UNEXTRACTED".to_string())
                            .or_default();
                        if samples.len() < 5 {
                            samples.push(format!("layer={}, handle={}", ly, h_hex_str));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Deduplicate nearby identical texts & stitch single-char tokens ONLY for internal semantic
    // analyzers (title block, grid tables, design notes, callouts). Keep `inspect.texts` strictly
    // physical (excluding synthetic STITCHED_TOKEN and template ATTDEF) so `inspect.texts_total`
    // matches `query --type ANY_TEXT` losslessly while `stitched_tokens_total` is reported separately.
    let dedup_texts = dedup_and_stitch_texts_rs(texts.clone());
    let (lossless_texts, stitched_tokens_total) = prepare_lossless_texts_rs(texts);
    dims.sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));

    let xrefs: Vec<String> = doc
        .block_records
        .iter()
        .filter(|b| b.flags.is_xref)
        .map(|b| b.name.clone())
        .collect();

    // Canonical sheet bbox + full extents bbox reusing already-collected `boxes` (matches
    // PreparedLayout::prepare across inspect, render, pdf, tiles without duplicating SortOrderIndex).
    let bbox_details = rich_ir::normalize::compute_smart_bbox_details_for_inspect(
        doc,
        path,
        &raw_layout,
        &ents,
        &layer_states,
        &blk_bboxes,
        &xclip_map,
        cos_a,
        sin_a,
        do_rot,
        visible_entities,
        &mut boxes,
    );
    let sheet_bbox = bbox_details
        .map(|r| BBoxDict::from_bounds(r.sheet.0, r.sheet.1, r.sheet.2, r.sheet.3));
    let extents_bbox = bbox_details
        .map(|r| BBoxDict::from_bounds(r.extents.0, r.extents.1, r.extents.2, r.extents.3));
    let bbox_outliers_excluded = bbox_details.map(|r| r.outliers_excluded).unwrap_or(0);
    let bbox = sheet_bbox.clone();
    drop(boxes);
    bind_dim_targets_rs(&mut dims, &geom_anchors, &dedup_texts, bbox.as_ref());

    // 4.3 Rotation normalization: detect dominant sheet text orientation (char-weighted mode)
    // so rotated drawings (e.g. 30° / 90°) yield identical layout semantics even with `--no-rotate`,
    // while NEVER tilting an upright (`0°`) outer border or title block when only an oblique main
    // view (e.g. a 37° route alignment) accounts for >= 55% of sheet text characters.
    let (cand_rot_rad, angle_samples) =
        detect_dominant_text_angle_with_samples(doc, &ents, &layer_states, do_rot, ucs_deg);
    let mut layout_rot_rad = cand_rot_rad;
    let mut precomputed_zero_layout: Option<(
        Vec<GridTableItem>,
        usize,
        bool,
        Option<String>,
        Option<TitleBlockInfo>,
    )> = None;
    if layout_rot_rad.abs() > 2.0_f64.to_radians() {
        use std::f64::consts::{PI, TAU};
        let upright_tol = 3.0_f64.to_radians();
        let upright_w: usize = angle_samples
            .iter()
            .filter(|&&(_, _, ang, _)| {
                let mut d = (ang + PI).rem_euclid(TAU) - PI;
                if d < -PI {
                    d += TAU;
                }
                d.abs() <= upright_tol
            })
            .map(|&(_, _, _, w)| w)
            .sum();
        if upright_w >= 6 {
            let (z_gt, z_tot, z_trunc, z_skip) = extract_grid_tables_rs(
                doc,
                &ents,
                &layer_states,
                &dedup_texts,
                &native_tables,
                bbox.as_ref(),
                do_rot,
                cos_a,
                sin_a,
            );
            let z_tb = extract_title_block_rs(&dedup_texts, &z_gt, bbox.as_ref());
            let mut has_upright_tb = false;
            if let Some(ref tb) = z_tb {
                let pad = ((tb.bbox[2] - tb.bbox[0]).max(tb.bbox[3] - tb.bbox[1]) * 0.05).max(1e-4);
                let (mut tb_up, mut tb_tot) = (0usize, 0usize);
                for &(sx, sy, ang, w) in &angle_samples {
                    if sx >= tb.bbox[0] - pad
                        && sx <= tb.bbox[2] + pad
                        && sy >= tb.bbox[1] - pad
                        && sy <= tb.bbox[3] + pad
                    {
                        tb_tot += w;
                        let mut d = (ang + PI).rem_euclid(TAU) - PI;
                        if d < -PI {
                            d += TAU;
                        }
                        if d.abs() <= upright_tol {
                            tb_up += w;
                        }
                    }
                }
                if tb_tot > 0 && tb_up * 2 >= tb_tot {
                    has_upright_tb = true;
                }
            }
            let rot_deg_mod90 = layout_rot_rad.to_degrees().abs().rem_euclid(90.0);
            let is_oblique_angle = rot_deg_mod90 > 5.0 && rot_deg_mod90 < 85.0;
            let has_upright_border = !has_upright_tb
                && is_oblique_angle
                && upright_w >= 12
                && has_axis_aligned_outer_border(
                    doc,
                    &ents,
                    &layer_states,
                    do_rot,
                    cos_a,
                    sin_a,
                    bbox.as_ref(),
                );
            if has_upright_tb || has_upright_border {
                rule_telemetry::record_hit("layout.rotation_guarded_upright_frame");
                layout_rot_rad = 0.0;
                precomputed_zero_layout = Some((z_gt, z_tot, z_trunc, z_skip, z_tb));
            }
        }
    }
    let do_layout_rot = layout_rot_rad.abs() > 2.0_f64.to_radians();
    if do_layout_rot {
        rule_telemetry::record_hit("layout.rotation_normalized");
    }

    // Pure-Rust reading-order rows, vertical single-char CJK stitching & line-drawn grid tables.
    // When `do_layout_rot`, normalize working geometry/texts into the canonical horizontal frame
    // (`-layout_rot_rad`), run layout analyzers there, and transform output bboxes/points back.
    let ole_tables = advanced_tables::extract_ole_tables_for_layout_rs(doc, &raw_layout, &layer_states);
    let (
        text_rows,
        vertical_labels,
        mut grid_tables,
        mut grid_tables_total,
        mut grid_tables_truncated,
        grid_tables_skipped_reason,
        mut title_block,
        mut design_notes,
        callout_clusters,
        layout_canon_bbox,
        layout_canon_grid_bboxes,
        layout_canon_note_bboxes,
        layout_canon_tb_bbox,
    ) = if do_layout_rot {
        let lcos = (-layout_rot_rad).cos();
        let lsin = (-layout_rot_rad).sin();
        let icos = layout_rot_rad.cos();
        let isin = layout_rot_rad.sin();
        let total_rad = (if do_rot { -ucs_deg.to_radians() } else { 0.0 }) - layout_rot_rad;
        let (comb_cos, comb_sin) = (total_rad.cos(), total_rad.sin());

        let rot_raw_texts: Vec<TextItem> = lossless_texts
            .iter()
            .map(|t| rotate_text_item_copy(t, lcos, lsin))
            .collect();
        let canon_texts = dedup_and_stitch_texts_rs(rot_raw_texts);
        let canon_native_tables: Vec<NativeTableItem> = native_tables
            .iter()
            .map(|nt| {
                let mut c = nt.clone();
                c.bbox = rot_bbox_aabb(nt.bbox, lcos, lsin);
                c
            })
            .collect();
        let canon_ole_tables: Vec<advanced_tables::OleTableItem> = ole_tables
            .iter()
            .map(|ot| {
                let mut c = ot.clone();
                c.bbox = rot_bbox_aabb(ot.bbox, lcos, lsin);
                c
            })
            .collect();
        let mut canon_boxes: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(visible_entities.min(65536));
        for &e in &ents {
            if !entity_is_visible(e, &layer_states) {
                continue;
            }
            if let Some(eb) = entity_bbox_rotated_indexed(
                doc,
                e,
                &blk_bboxes,
                Some(&xclip_map),
                comb_cos,
                comb_sin,
                true,
            ) {
                canon_boxes.push(eb);
            }
        }
        let canon_bbox = compute_smart_bbox_rs(&canon_boxes).or_else(|| bbox.clone());

        let tr = build_text_rows_rs(&canon_texts);
        let mut vl = extract_vertical_labels_rs(&canon_texts);
        let (mut gt, gt_tot, gt_trunc, gt_skip) = extract_grid_tables_rs(
            doc,
            &ents,
            &layer_states,
            &canon_texts,
            &canon_native_tables,
            canon_bbox.as_ref(),
            true,
            comb_cos,
            comb_sin,
        );
        let mut tb = extract_title_block_rs(&canon_texts, &gt, canon_bbox.as_ref());
        let mut dn = extract_design_notes_rs(
            &canon_texts,
            &gt,
            &canon_native_tables,
            &canon_ole_tables,
            tb.as_ref(),
        );
        let mut cc = extract_callout_clusters_rs(
            &ents,
            &layer_states,
            &canon_texts,
            &canon_native_tables,
            &gt,
            tb.as_ref(),
            &dn,
            true,
            comb_cos,
            comb_sin,
        );

        let canon_gt_bbs: Vec<[f64; 4]> = gt.iter().map(|g| g.bbox).collect();
        let canon_dn_bbs: Vec<[f64; 4]> = dn.iter().map(|n| n.bbox).collect();
        let canon_tb_bb = tb.as_ref().map(|t| t.bbox);

        for v in &mut vl {
            let (wx, wy) = rot_xy(v.x, v.y, icos, isin);
            v.x = r2(wx);
            v.y = r2(wy);
            v.bbox = rot_bbox_aabb(v.bbox, icos, isin);
        }
        for g in &mut gt {
            g.bbox = rot_bbox_aabb(g.bbox, icos, isin);
        }
        if let Some(ref mut t) = tb {
            t.bbox = rot_bbox_aabb(t.bbox, icos, isin);
        }
        for n in &mut dn {
            n.bbox = rot_bbox_aabb(n.bbox, icos, isin);
        }
        for c in &mut cc {
            let (wx, wy) = rot_xy(c.x, c.y, icos, isin);
            c.x = r2(wx);
            c.y = r2(wy);
            c.bbox = rot_bbox_aabb(c.bbox, icos, isin);
        }
        (
            tr,
            vl,
            gt,
            gt_tot,
            gt_trunc,
            gt_skip,
            tb,
            dn,
            cc,
            canon_bbox,
            canon_gt_bbs,
            canon_dn_bbs,
            canon_tb_bb,
        )
    } else {
        let tr = build_text_rows_rs(&dedup_texts);
        let vl = extract_vertical_labels_rs(&dedup_texts);
        let (gt, gt_tot, gt_trunc, gt_skip, tb) =
            if let Some((z_gt, z_tot, z_trunc, z_skip, z_tb)) = precomputed_zero_layout {
                (z_gt, z_tot, z_trunc, z_skip, z_tb)
            } else {
                let (gt, gt_tot, gt_trunc, gt_skip) = extract_grid_tables_rs(
                    doc,
                    &ents,
                    &layer_states,
                    &dedup_texts,
                    &native_tables,
                    bbox.as_ref(),
                    do_rot,
                    cos_a,
                    sin_a,
                );
                let tb = extract_title_block_rs(&dedup_texts, &gt, bbox.as_ref());
                (gt, gt_tot, gt_trunc, gt_skip, tb)
            };
        let dn = extract_design_notes_rs(
            &dedup_texts,
            &gt,
            &native_tables,
            &ole_tables,
            tb.as_ref(),
        );
        let cc = extract_callout_clusters_rs(
            &ents,
            &layer_states,
            &dedup_texts,
            &native_tables,
            &gt,
            tb.as_ref(),
            &dn,
            do_rot,
            cos_a,
            sin_a,
        );
        (
            tr,
            vl,
            gt,
            gt_tot,
            gt_trunc,
            gt_skip,
            tb,
            dn,
            cc,
            None,
            Vec::new(),
            Vec::new(),
            None,
        )
    };

    // Hybrid ModelSpace + PaperSpace Extraction:
    // When layout == "auto" resolves to Model and PaperSpace layouts contain title blocks / tables / notes,
    // scan non-empty PaperSpace layouts so standard hybrid sheets never lose their PaperSpace title block or BOM!
    if (layout_arg.is_empty() || layout_arg.eq_ignore_ascii_case("auto"))
        && raw_layout.eq_ignore_ascii_case("Model")
    {
        for ls_sum in &layouts {
            if ls_sum.raw_name.eq_ignore_ascii_case("Model") || ls_sum.entities == 0 {
                continue;
            }
            let Ok((_ps_raw, _ps_h, ps_ents, _)) =
                resolve_active_layout(doc, &ls_sum.raw_name, &layer_states)
            else {
                continue;
            };
            let mut ps_texts: Vec<TextItem> = Vec::new();
            let mut ps_dims: Vec<DimItem> = Vec::new();
            let mut ps_native_tables: Vec<NativeTableItem> = Vec::new();
            let mut ps_boxes: Vec<(f64, f64, f64, f64)> = Vec::new();
            let mut ps_stack: Vec<String> = Vec::new();
            for &pe in &ps_ents {
                if !entity_is_visible(pe, &layer_states) {
                    continue;
                }
                if let Some(eb) =
                    entity_bbox_rotated_indexed(doc, pe, &blk_bboxes, Some(&xclip_map), 1.0, 0.0, false)
                {
                    ps_boxes.push(eb);
                }
                let ply = pe.common().layer.clone();
                let paci = entity_aci_rs(pe, &layer_states);
                let ph_hex = format!("{:X}", pe.common().handle.value());
                match pe {
                    EntityType::Text(t) => {
                        referenced_styles.insert(t.style.to_ascii_lowercase());
                        let txt = decode_cad_text_with_font_rs(
                            &t.value,
                            style_font_name(&text_style_fonts, &t.style),
                        )
                        .trim()
                        .to_string();
                        if !txt.is_empty() {
                            let (ox, oy) = text_anchor_ocs(t);
                            let (cox, coy) = text_entity_visual_center_ocs(t, &txt, &text_styles);
                            ps_texts.push(TextItem {
                                x: r2(ox),
                                y: r2(oy),
                                cx: cox,
                                cy: coy,
                                text: txt,
                                etype: "TEXT".to_string(),
                                layer: ply,
                                aci: paci,
                                height: r2(t.height),
                                handle: Some(ph_hex),
                            });
                        }
                    }
                    EntityType::MText(m) => {
                        referenced_styles.insert(m.style.to_ascii_lowercase());
                        let txt = strip_mtext_formatting_with_font(
                            &m.value,
                            style_font_name(&text_style_fonts, &m.style),
                        );
                        if !txt.is_empty() {
                            let (cox, coy) = mtext_entity_visual_center_wcs(m, &txt, &text_styles);
                            ps_texts.push(TextItem {
                                x: r2(m.insertion_point.x),
                                y: r2(m.insertion_point.y),
                                cx: cox,
                                cy: coy,
                                text: txt,
                                etype: "MTEXT".to_string(),
                                layer: ply,
                                aci: paci,
                                height: r2(m.height),
                                handle: Some(ph_hex),
                            });
                        }
                    }
                    EntityType::Table(tb) => {
                        extract_table_entity(
                            doc,
                            pe,
                            tb,
                            &ply,
                            paci,
                            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                            &blk_bboxes,
                            &xclip_map,
                            false,
                            1.0,
                            0.0,
                            Some(&ls_sum.name),
                            &mut ps_texts,
                            &mut ps_native_tables,
                        );
                    }
                    EntityType::Insert(ins) => {
                        for att in &ins.attributes {
                            if att.flags.invisible {
                                continue;
                            }
                            referenced_styles.insert(att.text_style.to_ascii_lowercase());
                            let txt = decode_cad_text_with_font_rs(
                                &att.value,
                                style_font_name(&text_style_fonts, &att.text_style),
                            )
                            .trim()
                            .to_string();
                            if !txt.is_empty() {
                                let (ox, oy) = ocs_xy(att.normal.z, att.insertion_point.x, att.insertion_point.y);
                                ps_texts.push(TextItem {
                                    x: r2(ox),
                                    y: r2(oy),
                                    cx: ox,
                                    cy: oy,
                                    text: txt,
                                    etype: "ATTRIB".to_string(),
                                    layer: att.common.layer.clone(),
                                    aci: paci,
                                    height: r2(att.height),
                                    handle: Some(ph_hex.clone()),
                                });
                            }
                        }
                        let bp = doc
                            .block_records
                            .get(&ins.block_name)
                            .map(|br| (br.base_point.x, br.base_point.y))
                            .unwrap_or((0.0, 0.0));
                        let clip = resolve_insert_xclip_wcs_indexed(doc, &xclip_map, ins);
                        let rows = (ins.row_count.max(1) as usize).min(200);
                        let cols = (ins.column_count.max(1) as usize).min(200);
                        for r in 0..rows {
                            for c in 0..cols {
                                if r * cols + c >= 2500 {
                                    break;
                                }
                                let mat = insert_cell_affine(ins, bp, r, c);
                                collect_block_annotations(
                                    doc,
                                    &ins.block_name,
                                    &layer_states,
                                    &text_styles,
                                    &text_style_fonts,
                                    &blk_bboxes,
                                    &xclip_map,
                                    mat,
                                    &ply,
                                    paci,
                                    clip,
                                    false,
                                    1.0,
                                    0.0,
                                    1,
                                    &mut ps_stack,
                                    Some(&ls_sum.name),
                                    &mut referenced_styles,
                                    &mut ps_texts,
                                    &mut ps_dims,
                                    &mut ps_native_tables,
                                    &mut None,
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            if ps_texts.is_empty() && ps_native_tables.is_empty() {
                continue;
            }
            let ps_texts = dedup_and_stitch_texts_rs(ps_texts);
            let ps_bbox = compute_smart_bbox_rs(&ps_boxes);
            let (mut ps_grid_tables, ps_gt_tot, ps_gt_trunc, _) = extract_grid_tables_rs(
                doc,
                &ps_ents,
                &layer_states,
                &ps_texts,
                &ps_native_tables,
                ps_bbox.as_ref(),
                false,
                1.0,
                0.0,
            );
            for gt in &mut ps_grid_tables {
                gt.space = Some(ls_sum.name.clone());
            }
            let ps_tb = extract_title_block_rs(&ps_texts, &ps_grid_tables, ps_bbox.as_ref());
            if title_block.is_none() && ps_tb.is_some() {
                title_block = ps_tb.clone();
            }
            let mut ps_notes = extract_design_notes_rs(
                &ps_texts,
                &ps_grid_tables,
                &ps_native_tables,
                &[],
                ps_tb.as_ref(),
            );
            for dn in &mut ps_notes {
                dn.space = Some(ls_sum.name.clone());
            }
            native_tables.extend(ps_native_tables);
            grid_tables_total += ps_gt_tot;
            if ps_gt_trunc || grid_tables.len() + ps_grid_tables.len() > 64 {
                grid_tables_truncated = true;
            }
            for gt in ps_grid_tables {
                if grid_tables.len() >= 64 {
                    grid_tables_truncated = true;
                    break;
                }
                grid_tables.push(gt);
            }
            design_notes.extend(ps_notes);
        }
    }

    let mut solid_3d_count: usize = *has_3d.get("3DSOLID").unwrap_or(&0)
        + *has_3d.get("SURFACE").unwrap_or(&0)
        + *has_3d.get("MESH").unwrap_or(&0)
        + *has_3d.get("POLYFACE").unwrap_or(&0)
        + *has_3d.get("POLYFACE_MESH").unwrap_or(&0)
        + *has_3d.get("POLYGONMESH").unwrap_or(&0);
    let mut denom_3d = visible_entities.max(1);
    // If active layout is PaperSpace with VIEWPORT(s), also inspect *Model_Space for 3D solids
    if !raw_layout.eq_ignore_ascii_case("Model")
        && entity_types.get("VIEWPORT").copied().unwrap_or(0) > 0
    {
        if let Some(mbr) = doc.block_records.get("*Model_Space") {
            let mut m_vis = 0usize;
            let mut m_3d = 0usize;
            for &mh in &mbr.entity_handles {
                if let Some(me) = doc.get_entity(mh) {
                    if !entity_is_visible(me, &layer_states) {
                        continue;
                    }
                    m_vis += 1;
                    let k3d = match me {
                        EntityType::Solid3D(_) => Some("3DSOLID"),
                        EntityType::Surface(_) => Some("SURFACE"),
                        EntityType::Mesh(_) => Some("MESH"),
                        EntityType::PolyfaceMesh(_) => Some("POLYFACE"),
                        EntityType::PolygonMesh(_) => Some("POLYGONMESH"),
                        _ => None,
                    };
                    if let Some(k) = k3d {
                        m_3d += 1;
                        *has_3d.entry(k.to_string()).or_insert(0) += 1;
                    }
                }
            }
            if m_3d > solid_3d_count {
                solid_3d_count = m_3d;
                denom_3d = m_vis.max(1);
            }
        }
    }
    let (needs_oda_fallback, oda_fallback_reason) = if solid_3d_count >= 5
        && (solid_3d_count * 2 >= denom_3d
            || (solid_3d_count >= 20 && dedup_texts.len() < 15))
    {
        (
            true,
            Some(format!("3d_solid_dominant({solid_3d_count}/{denom_3d})")),
        )
    } else {
        (false, None)
    };

    let rich_other_layouts: Vec<LayoutSummary> = layouts
        .iter()
        .filter(|l| l.raw_name != raw_layout && (l.entities >= 20 || l.annotations >= 5))
        .cloned()
        .collect();
    let other_layouts: Vec<OtherLayoutHint> = layouts
        .iter()
        .filter(|l| l.raw_name != raw_layout && l.entities > 0)
        .map(|l| OtherLayoutHint {
            name: l.name.clone(),
            entities: l.entities,
            texts: l.annotations,
            hint: format!("Re-run with --layout \"{}\"", l.name),
        })
        .collect();

    let geodata = tiles::extract_geodata_rs(doc, Some(path));
    let diagonal_headers: Vec<advanced_tables::DiagonalHeaderInfo> =
        advanced_tables::detect_all_diagonal_headers_rs(
            doc,
            &ents,
            &grid_tables,
            &dedup_texts,
            do_rot,
            cos_a,
            sin_a,
        )
        .into_iter()
        .map(|(_, info)| info)
        .collect();
    let stitched_tables = advanced_tables::stitch_split_tables_rs(&grid_tables, &native_tables);
    if proxy_fallback_extracted_count > 0 {
        warning_counts.insert(
            "ACAD_PROXY_FALLBACK".to_string(),
            proxy_fallback_extracted_count,
        );
    }
    if unextracted_proxy_count > 0 {
        warning_counts.insert(
            "ACAD_PROXY_UNEXTRACTED".to_string(),
            unextracted_proxy_count,
        );
    }
    let unrendered_ole = ole_tables.iter().filter(|o| !o.extracted).count();
    let (needs_oda_fallback, oda_fallback_reason) = if needs_oda_fallback {
        (needs_oda_fallback, oda_fallback_reason)
    } else if unrendered_ole > 0 {
        (true, Some(format!("ole2frame_unrendered({unrendered_ole})")))
    } else if probe.tianzheng_suspected {
        (true, Some("tianzheng_suspected".to_string()))
    } else if probe.unknown_entities > 0 {
        (
            true,
            Some(format!("unknown_entities({})", probe.unknown_entities)),
        )
    } else if unextracted_proxy_count > 0 {
        (
            true,
            Some(format!(
                "unextracted_proxy_entities({unextracted_proxy_count})"
            )),
        )
    } else {
        (false, None)
    };
    let xref_status = fidelity_ext::collect_xref_status_rs(doc, path);

    // Missing SHX font telemetry (check referenced TextStyle .shx names against CADPEEK_SHX_DIR / standard dirs)
    let shx_reg = render::cached_shx_registry(None);
    let mut missing_shx_seen: HashSet<String> = HashSet::new();
    let mut missing_shx_fonts: Vec<String> = Vec::new();
    for ts in doc.text_styles.iter() {
        let ts_key = ts.name.to_ascii_lowercase();
        if !referenced_styles.is_empty() && !referenced_styles.contains(&ts_key) {
            continue;
        }
        for (fname, is_big) in [(&ts.font_file, false), (&ts.big_font_file, true)] {
            let trimmed = fname.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            let is_ttf = lower.ends_with(".ttf") || lower.ends_with(".ttc") || lower.ends_with(".otf");
            if is_ttf {
                continue;
            }
            if lower.ends_with(".shx") || is_big || !lower.contains('.') {
                if shx_reg.get(trimmed).is_none() && missing_shx_seen.insert(lower) {
                    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).to_string();
                    missing_shx_fonts.push(base);
                }
            }
        }
    }
    missing_shx_fonts.sort();
    let calibrated_scale = compute_calibrated_scale_from_dims(&dims);
    let raw_unit_mismatch = detect_unit_mismatch_from_texts(
        doc.header.insertion_units,
        design_notes
            .iter()
            .map(|n| n.text.as_str())
            .chain(dedup_texts.iter().map(|t| t.text.as_str())),
    );
    let (_, _, _, emit_unit_warn) = resolve_area_m2_calibration(
        None,
        None,
        doc.header.insertion_units,
        None,
        raw_unit_mismatch.as_ref(),
        calibrated_scale.as_ref(),
    );
    let unit_mismatch_warning = if emit_unit_warn {
        raw_unit_mismatch
    } else {
        None
    };

    let (depth_truncated_count, cycle_refs_count) = count_block_limits(doc, &ents, &layer_states);
    if depth_truncated_count > 0 {
        warning_counts.insert("block_depth_truncated".to_string(), depth_truncated_count);
    }
    if cycle_refs_count > 0 {
        warning_counts.insert("block_cycle_refs".to_string(), cycle_refs_count);
    }
    if probe.invalid_entities > 0 {
        warning_counts.insert("invalid_coordinates".to_string(), probe.invalid_entities);
        if !probe.invalid_entity_samples.is_empty() {
            warning_samples.insert(
                "invalid_coordinates".to_string(),
                probe.invalid_entity_samples.clone(),
            );
        }
    }

    let mut degraded_reasons: Vec<String> = Vec::new();
    if solid_3d_count >= 5
        && (solid_3d_count * 2 >= denom_3d || (solid_3d_count >= 20 && dedup_texts.len() < 15))
    {
        degraded_reasons.push(format!("3d_solid_dominant({solid_3d_count}/{denom_3d})"));
    }
    if unrendered_ole > 0 {
        degraded_reasons.push(format!("ole2frame_unrendered({unrendered_ole})"));
    }
    if probe.tianzheng_suspected {
        degraded_reasons.push("tianzheng_suspected".to_string());
    }
    if probe.unknown_entities > 0 {
        degraded_reasons.push(format!("unknown_entities({})", probe.unknown_entities));
    }
    if unextracted_proxy_count > 0 {
        degraded_reasons.push(format!("unextracted_proxy_entities({unextracted_proxy_count})"));
    }
    if probe.invalid_entities > 0 {
        degraded_reasons.push(format!("invalid_coordinates({})", probe.invalid_entities));
    }
    if depth_truncated_count > 0 {
        degraded_reasons.push(format!("block_depth_truncated({depth_truncated_count})"));
    }
    if cycle_refs_count > 0 {
        degraded_reasons.push(format!("block_cycle_refs({cycle_refs_count})"));
    }
    if !missing_shx_fonts.is_empty() {
        degraded_reasons.push(format!("missing_shx_fonts({})", missing_shx_fonts.len()));
    }
    let degraded = !degraded_reasons.is_empty();
    let dynamic_fields = collect_dynamic_fields_rs(doc);

    Ok(InspectOutput {
        probe,
        active_layout: decode_cad_text_rs(&raw_layout),
        raw_layout,
        ucs_deg,
        visible_entities,
        bbox,
        sheet_bbox,
        extents_bbox,
        bbox_outliers_excluded,
        layouts,
        rich_other_layouts,
        other_layouts,
        entity_types,
        layers_counts,
        aci_counts,
        texts: lossless_texts,
        text_rows,
        vertical_labels,
        callout_clusters,
        dims,
        native_tables,
        grid_tables,
        grid_tables_total,
        grid_tables_truncated,
        grid_tables_skipped_reason,
        design_notes,
        title_block,
        xrefs,
        has_3d,
        needs_oda_fallback,
        oda_fallback_reason,
        degraded,
        degraded_reasons,
        calibrated_scale,
        warning_counts,
        warning_samples,
        entity_rows,
        geodata,
        diagonal_headers,
        stitched_tables,
        ole_tables,
        xref_status,
        missing_shx_fonts,
        unit_mismatch_warning,
        depth_truncated_count,
        cycle_refs_count,
        stitched_tokens_total,
        dynamic_fields,
        layout_rot_rad: if do_layout_rot { layout_rot_rad } else { 0.0 },
        layout_canon_bbox,
        layout_canon_grid_bboxes,
        layout_canon_note_bboxes,
        layout_canon_tb_bbox,
    })
}

pub fn truncate_json_array(val: Option<&mut serde_json::Value>, cap: usize) -> (usize, bool) {
    let Some(serde_json::Value::Array(arr)) = val else {
        return (0, false);
    };
    let total = arr.len();
    if total > cap {
        arr.truncate(cap);
        (total, true)
    } else {
        (total, false)
    }
}

pub fn cap_text_rows_byte_budget(val: Option<&mut serde_json::Value>, max_bytes: usize) -> bool {
    let Some(serde_json::Value::Array(arr)) = val else {
        return false;
    };
    if arr.is_empty() {
        return false;
    }
    let current_bytes = serde_json::to_string(arr).map(|s| s.len()).unwrap_or(0);
    if current_bytes <= max_bytes {
        return false;
    }
    let mut kept = 0usize;
    let mut acc_bytes = 2usize;
    for item in arr.iter() {
        let item_len = serde_json::to_string(item).map(|s| s.len() + 1).unwrap_or(64);
        if kept > 0 && acc_bytes + item_len > max_bytes {
            break;
        }
        acc_bytes += item_len;
        kept += 1;
    }
    arr.truncate(kept.max(1));
    true
}

pub fn format_inspect_obj_value(
    res: &InspectOutput,
    fields: Option<&str>,
    full: bool,
    max_texts: usize,
    include_entities: bool,
) -> serde_json::Value {
    let mut val = serde_json::to_value(res).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ok".into(), serde_json::Value::Bool(true));
        let entity_rows_total = res.entity_rows.len();
        let entity_rows_omitted = !include_entities;
        if include_entities {
            obj.insert("entity_rows".into(), serde_json::json!(res.entity_rows));
        }
        if full {
            obj.insert("summary_mode".into(), serde_json::Value::Bool(false));
            obj.insert("texts_total".into(), serde_json::json!(res.texts.len()));
            obj.insert("texts_truncated".into(), serde_json::Value::Bool(false));
            obj.insert("dims_total".into(), serde_json::json!(res.dims.len()));
            obj.insert("dims_truncated".into(), serde_json::Value::Bool(false));
            obj.insert(
                "callout_clusters_total".into(),
                serde_json::json!(res.callout_clusters.len()),
            );
            obj.insert(
                "callout_clusters_truncated".into(),
                serde_json::Value::Bool(false),
            );
            obj.insert(
                "entity_rows_total".into(),
                serde_json::json!(entity_rows_total),
            );
            obj.insert(
                "entity_rows_omitted".into(),
                serde_json::Value::Bool(entity_rows_omitted),
            );
        } else {
            let (texts_total, texts_truncated) =
                truncate_json_array(obj.get_mut("texts"), max_texts);
            let (dims_total, dims_truncated) =
                truncate_json_array(obj.get_mut("dims"), max_texts);
            let (callout_clusters_total, callout_clusters_truncated) =
                truncate_json_array(obj.get_mut("callout_clusters"), max_texts);

            obj.insert("summary_mode".into(), serde_json::Value::Bool(true));
            obj.insert("texts_total".into(), serde_json::json!(texts_total));
            obj.insert("texts_truncated".into(), serde_json::Value::Bool(texts_truncated));
            obj.insert("dims_total".into(), serde_json::json!(dims_total));
            obj.insert("dims_truncated".into(), serde_json::Value::Bool(dims_truncated));
            obj.insert(
                "callout_clusters_total".into(),
                serde_json::json!(callout_clusters_total),
            );
            obj.insert(
                "callout_clusters_truncated".into(),
                serde_json::Value::Bool(callout_clusters_truncated),
            );
            obj.insert(
                "entity_rows_total".into(),
                serde_json::json!(entity_rows_total),
            );
            obj.insert(
                "entity_rows_omitted".into(),
                serde_json::Value::Bool(entity_rows_omitted),
            );
            obj.insert(
                "hint".into(),
                serde_json::json!("Use cad_query(file, bbox=frame_or_subview_bbox, types=['DIMENSION'|'ANY_TEXT'], offset=0, limit=200) or cad_query(file, text='关键词', bbox=...) from offset=0 for lossless retrieval."),
            );
        }
        if let Some(csv) = fields {
            let wanted: HashSet<&str> = csv
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            if !wanted.is_empty() {
                obj.retain(|k, _| {
                    k == "ok"
                        || k.ends_with("_truncated")
                        || k.ends_with("_total")
                        || wanted.contains(k.as_str())
                });
            }
        }
    }
    val
}

pub fn attach_frames_to_inspect_obj(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    fr: &batch_frames::FramesOutput,
) {
    obj.insert("multi_frame".into(), serde_json::Value::Bool(fr.frame_count > 1));
    obj.insert(
        "frames".into(),
        serde_json::json!({
            "frame_count": fr.frame_count,
            "total_frames_detected": fr.total_frames_detected,
            "frames_truncated": fr.frames_truncated,
            "frames": fr.frames,
        }),
    );
    if !fr.sub_views.is_empty() {
        obj.insert("sub_views".into(), serde_json::json!(fr.sub_views));
    }
}

/// Apply an explicit `--budget-tokens N` cap to a serialized `inspect` JSON object without altering
/// default JSON field types when `--budget-tokens` is omitted. Prunes in reverse agent priority:
/// duplicate frame payloads / dynamic_fields -> dims -> texts -> callouts/verticals -> tables ->
/// design_notes, always preserving `title_block`, bboxes, `degraded_reasons`, `calibrated_scale`,
/// `other_layouts`, and lossless `retrieval_hints`.
pub fn apply_inspect_token_budget(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    budget_tokens: usize,
    file_hint: &str,
) {
    if budget_tokens == 0 {
        return;
    }
    let max_bytes = budget_tokens.saturating_mul(4).max(1024);
    let cur_len = |m: &serde_json::Map<String, serde_json::Value>| -> usize {
        serde_json::to_string(m).map(|s| s.len()).unwrap_or(0)
    };
    if cur_len(obj) <= max_bytes {
        return;
    }

    let mut pruned: Vec<String> = Vec::new();
    let mut hints: BTreeMap<String, String> = BTreeMap::new();

    // Step 1: Drop redundant copies inside frames[] (preserving design_note_indices & compact frame meta)
    // and dynamic_fields.
    if let Some(fr_obj) = obj.get_mut("frames").and_then(|v| v.as_object_mut()) {
        if let Some(arr) = fr_obj.get_mut("frames").and_then(|v| v.as_array_mut()) {
            let mut stripped_notes = false;
            let mut stripped_tb = false;
            for f in arr.iter_mut() {
                if let Some(fm) = f.as_object_mut() {
                    if fm.remove("design_notes").is_some() {
                        stripped_notes = true;
                    }
                    if fm.remove("matched_title_block").is_some() {
                        stripped_tb = true;
                    }
                }
            }
            if stripped_notes {
                pruned.push("frames[].design_notes".to_string());
                hints.insert(
                    "frames[].design_notes".to_string(),
                    "Use top-level design_notes indexed by frames[].design_note_indices".to_string(),
                );
            }
            if stripped_tb {
                pruned.push("frames[].matched_title_block".to_string());
            }
        }
    }
    if cur_len(obj) > max_bytes {
        if obj
            .get("dynamic_fields")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
        {
            obj.insert("dynamic_fields".into(), serde_json::json!([]));
            pruned.push("dynamic_fields".to_string());
        }
    }

    // Step 2: Progressively prune dims -> texts -> callout_clusters/vertical_labels -> tables -> design_notes
    let steps: &[(&str, &str, Option<&str>)] = &[
        (
            "dims",
            "dims_truncated",
            Some("query \"{file}\" --type DIMENSION --offset 0 --limit 200 --json"),
        ),
        (
            "texts",
            "texts_truncated",
            Some("query \"{file}\" --type ANY_TEXT --offset 0 --limit 200 --json"),
        ),
        ("callout_clusters", "callout_clusters_truncated", None),
        ("vertical_labels", "", None),
        (
            "native_tables",
            "",
            Some("query \"{file}\" --type ACAD_TABLE_CELL --offset 0 --limit 200 --json"),
        ),
        (
            "grid_tables",
            "grid_tables_truncated",
            Some("inspect \"{file}\" --fields grid_tables --full --json"),
        ),
        (
            "design_notes",
            "",
            Some("inspect \"{file}\" --fields design_notes --full --json"),
        ),
    ];

    for &(field, trunc_flag, hint_tpl) in steps {
        if cur_len(obj) <= max_bytes {
            break;
        }
        let cur_n = obj
            .get(field)
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        if cur_n == 0 {
            continue;
        }
        // First try halving down to a small preview (min 5), then empty if still over budget.
        for &target in &[cur_n / 3, 5usize, 0usize] {
            if cur_len(obj) <= max_bytes {
                break;
            }
            if target < cur_n {
                if let Some(arr) = obj.get_mut(field).and_then(|v| v.as_array_mut()) {
                    arr.truncate(target);
                }
                if !trunc_flag.is_empty() {
                    obj.insert(trunc_flag.into(), serde_json::Value::Bool(true));
                }
                if !pruned.iter().any(|p| p == field) {
                    pruned.push(field.to_string());
                }
                if let Some(tpl) = hint_tpl {
                    hints.insert(
                        field.to_string(),
                        format!("maiyulao-cad {}", tpl.replace("{file}", file_hint)),
                    );
                }
            }
        }
    }

    if !pruned.is_empty() {
        obj.insert("budget_tokens".into(), serde_json::json!(budget_tokens));
        obj.insert("budget_pruned".into(), serde_json::json!(pruned));
        if !hints.is_empty() {
            obj.insert("retrieval_hints".into(), serde_json::json!(hints));
        }
    }
}

fn is_single_numeric_token_char(s: &str) -> bool {
    let mut cs = s.trim().chars();
    let Some(c) = cs.next() else {
        return false;
    };
    cs.next().is_none()
        && (c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | ':' | 'm' | 'M' | '%'))
}

fn looks_like_stitched_numeric_value(s: &str) -> bool {
    let digits = s.chars().filter(|c| c.is_ascii_digit()).count();
    if digits < 2 || s.len() < 3 || s.len() > 24 {
        return false;
    }
    let body = s.trim_end_matches(|c| matches!(c, 'm' | 'M' | '%'));
    if body.is_empty() {
        return false;
    }
    let first = body.chars().next().unwrap_or('\0');
    if !(first.is_ascii_digit() || first == '+' || first == '-') {
        return false;
    }
    let dot_cnt = body.matches('.').count();
    let colon_cnt = body.matches(':').count();
    dot_cnt <= 1
        && colon_cnt <= 1
        && (dot_cnt == 1 || colon_cnt == 1 || digits >= 3)
        && body
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | ':'))
}

#[inline]
pub(crate) fn is_stitchable_text_etype(etype: &str) -> bool {
    matches!(
        etype,
        "TEXT" | "MTEXT" | "ATTRIB" | "ACAD_PROXY_TEXT"
    )
}

pub(crate) fn collect_stitched_numeric_tokens(texts: &[TextItem]) -> (Vec<bool>, Vec<TextItem>) {
    let mut single_indices: Vec<usize> = texts
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            (is_stitchable_text_etype(&t.etype)
                && t.height.abs() > 1e-6
                && is_single_numeric_token_char(&t.text))
            .then_some(i)
        })
        .collect();
    let mut consumed = vec![false; texts.len()];
    let mut added: Vec<TextItem> = Vec::new();
    if single_indices.len() < 3 {
        return (consumed, added);
    }
    single_indices.sort_by(|&a, &b| {
        texts[a]
            .x
            .total_cmp(&texts[b].x)
            .then_with(|| texts[a].y.total_cmp(&texts[b].y))
            .then_with(|| texts[a].handle.cmp(&texts[b].handle))
    });
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let compatible = |a: usize, b: usize| -> Option<(f64, f64)> {
        let ta = &texts[a];
        let tb = &texts[b];
        if !tb.layer.eq_ignore_ascii_case(&ta.layer) {
            return None;
        }
        let ha = ta.height.abs();
        let hb = tb.height.abs();
        if hb < ha * 0.82 || hb > ha * 1.22 {
            return None;
        }
        let h_avg = 0.5 * (ha + hb);
        let d = (tb.x - ta.x).hypot(tb.y - ta.y);
        if d >= h_avg * 0.08 && d <= h_avg * 2.25 {
            Some((d, h_avg))
        } else {
            None
        }
    };
    let window_for = |curr: usize| -> &[usize] {
        let x0 = texts[curr].x;
        let span = texts[curr].height.abs() * 3.6;
        let lo = single_indices.partition_point(|&idx| texts[idx].x < x0 - span);
        let hi = single_indices.partition_point(|&idx| texts[idx].x <= x0 + span);
        &single_indices[lo..hi]
    };

    for &i in &single_indices {
        if consumed[i] {
            continue;
        }
        let mut best_j: Option<(usize, f64)> = None;
        for &j in window_for(i) {
            if j == i || consumed[j] {
                continue;
            }
            if let Some((d, _)) = compatible(i, j) {
                if best_j.is_none_or(|(_, bd)| d < bd) {
                    best_j = Some((j, d));
                }
            }
        }
        let Some((j, d0)) = best_j else {
            continue;
        };
        let mut ux = (texts[j].x - texts[i].x) / d0;
        let mut uy = (texts[j].y - texts[i].y) / d0;
        let flip = ux < -0.1 || (ux.abs() <= 0.1 && uy < 0.0);
        if flip {
            ux = -ux;
            uy = -uy;
        }
        let (mut head, mut tail) = if flip { (j, i) } else { (i, j) };
        let mut front = vec![head];
        let mut back = vec![tail];
        let mut in_chain: HashSet<usize> = [i, j].into_iter().collect();
        let mut sep_cnt = [i, j]
            .iter()
            .filter(|&&idx| matches!(texts[idx].text.trim(), "." | ":"))
            .count();

        let step_dir = |from: usize, to: usize, d: f64| -> (f64, f64) {
            ((texts[to].x - texts[from].x) / d, (texts[to].y - texts[from].y) / d)
        };
        let pick_neighbor = |curr: usize,
                             anchor: usize,
                             cur_dir: (f64, f64),
                             forbid_unit: bool,
                             sep_cnt: usize,
                             in_chain: &HashSet<usize>|
         -> Option<(usize, (f64, f64))> {
            let mut best: Option<(usize, f64, (f64, f64))> = None;
            for &k in window_for(curr) {
                if consumed[k] || in_chain.contains(&k) {
                    continue;
                }
                let Some((d, h_avg)) = compatible(curr, k) else {
                    continue;
                };
                let kt = texts[k].text.trim();
                if forbid_unit && matches!(kt, "m" | "M" | "%") {
                    continue;
                }
                if matches!(kt, "." | ":") && sep_cnt >= 1 {
                    continue;
                }
                let step_u = step_dir(curr, k, d);
                let dot = step_u.0 * cur_dir.0 + step_u.1 * cur_dir.1;
                if dot < 0.20 {
                    continue;
                }
                let cx = texts[k].x - texts[anchor].x;
                let cy = texts[k].y - texts[anchor].y;
                let clen = cx.hypot(cy);
                if clen > 1e-6 && ((cx / clen) * step_u.0 + (cy / clen) * step_u.1) < 0.0 {
                    continue;
                }
                let score = d + (1.0 - dot) * (0.65 * h_avg);
                if best.is_none_or(|(_, bs, _)| score < bs) {
                    best = Some((k, score, step_u));
                }
            }
            best.map(|(k, _, u)| (k, u))
        };

        let mut fwd_dir = (ux, uy);
        while front.len() + back.len() < 24 {
            if matches!(texts[tail].text.trim(), "m" | "M" | "%") {
                break;
            }
            let Some((nk, step_u)) =
                pick_neighbor(tail, head, fwd_dir, false, sep_cnt, &in_chain)
            else {
                break;
            };
            if matches!(texts[nk].text.trim(), "." | ":") {
                sep_cnt += 1;
            }
            in_chain.insert(nk);
            back.push(nk);
            tail = nk;
            let nx = 0.55 * fwd_dir.0 + 0.45 * step_u.0;
            let ny = 0.55 * fwd_dir.1 + 0.45 * step_u.1;
            let nl = nx.hypot(ny).max(1e-9);
            fwd_dir = (nx / nl, ny / nl);
        }
        let mut back_dir = (-ux, -uy);
        while front.len() + back.len() < 24 {
            if matches!(texts[head].text.trim(), "+" | "-") {
                break;
            }
            let Some((pk, step_u)) =
                pick_neighbor(head, tail, back_dir, true, sep_cnt, &in_chain)
            else {
                break;
            };
            if matches!(texts[pk].text.trim(), "." | ":") {
                sep_cnt += 1;
            }
            in_chain.insert(pk);
            front.push(pk);
            head = pk;
            let nx = 0.55 * back_dir.0 + 0.45 * step_u.0;
            let ny = 0.55 * back_dir.1 + 0.45 * step_u.1;
            let nl = nx.hypot(ny).max(1e-9);
            back_dir = (nx / nl, ny / nl);
        }

        front.reverse();
        front.extend(back);
        if front.len() < 3 {
            continue;
        }
        let f0 = &texts[front[0]];
        let f1 = &texts[front[front.len() - 1]];
        let cdx = f1.x - f0.x;
        let cdy = f1.y - f0.y;
        let clen = cdx.hypot(cdy).max(1e-9);
        let cu_x = cdx / clen;
        let cu_y = cdy / clen;
        if cu_x < -0.1 || (cu_x.abs() <= 0.1 && cu_y < 0.0) {
            front.reverse();
        }
        let joined: String = front.iter().map(|&k| texts[k].text.trim()).collect();
        if !looks_like_stitched_numeric_value(&joined) {
            continue;
        }
        let first = &texts[front[0]];
        let last = &texts[front[front.len() - 1]];
        for &k in &front {
            consumed[k] = true;
        }
        added.push(TextItem {
            x: first.x,
            y: first.y,
            cx: 0.5 * (first.cx + last.cx),
            cy: 0.5 * (first.cy + last.cy),
            text: joined,
            etype: "STITCHED_TOKEN".to_string(),
            layer: first.layer.clone(),
            aci: first.aci,
            height: r2(first.height),
            handle: first.handle.clone(),
        });
    }
    (consumed, added)
}

fn stitch_collinear_numeric_tokens(texts: &mut Vec<TextItem>) {
    let (consumed, added) = collect_stitched_numeric_tokens(texts);
    if added.is_empty() {
        return;
    }
    let mut kept: Vec<TextItem> = texts
        .drain(..)
        .enumerate()
        .filter_map(|(i, t)| (!consumed[i]).then_some(t))
        .collect();
    kept.extend(added);
    kept.sort_by(|a, b| {
        b.y.total_cmp(&a.y)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.handle.cmp(&b.handle))
    });
    *texts = kept;
}

fn prepare_lossless_texts_rs(mut texts: Vec<TextItem>) -> (Vec<TextItem>, usize) {
    let mut existing_set: HashSet<(i64, i64, String)> = HashSet::with_capacity(texts.len());
    for t in &texts {
        let s = t.text.trim();
        if !s.is_empty() {
            existing_set.insert((
                (t.cx * 10.0).round() as i64,
                (t.cy * 10.0).round() as i64,
                s.to_string(),
            ));
        }
    }
    // Count derived STITCHED_TOKENs separately without mixing synthetic items into physical `inspect.texts`.
    let (_, added) = collect_stitched_numeric_tokens(&texts);
    let mut stitched_added = 0usize;
    for st in added {
        let key = (
            (st.cx * 10.0).round() as i64,
            (st.cy * 10.0).round() as i64,
            st.text,
        );
        if existing_set.insert(key) {
            stitched_added += 1;
        }
    }
    texts.sort_by(|a, b| {
        b.y.total_cmp(&a.y)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.handle.cmp(&b.handle))
    });
    (texts, stitched_added)
}

fn dedup_and_stitch_texts_rs(mut texts: Vec<TextItem>) -> Vec<TextItem> {
    texts.sort_by(|a, b| {
        b.y.total_cmp(&a.y)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.handle.cmp(&b.handle))
    });
    let mut dedup_texts: Vec<TextItem> = Vec::with_capacity(texts.len());
    for it in texts {
        let dup = dedup_texts.iter().rev().take(32).any(|d| {
            let tol = (it.height.abs().max(d.height.abs()) * 0.15).clamp(1e-4, 0.5);
            (it.x - d.x).abs() < tol && (it.y - d.y).abs() < tol && it.text == d.text
        });
        if !dup {
            dedup_texts.push(it);
        }
    }
    stitch_collinear_numeric_tokens(&mut dedup_texts);
    dedup_texts
}

fn build_text_rows_rs(texts: &[TextItem]) -> Vec<TextRowItem> {
    if texts.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<&TextItem> = texts.iter().collect();
    sorted.sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));
    let mut hs: Vec<f64> = sorted
        .iter()
        .map(|t| t.height.abs())
        .filter(|&h| h.is_finite() && h > 1e-6)
        .collect();
    hs.sort_by(|a, b| a.total_cmp(b));
    let med_h = hs.get(hs.len() / 2).copied().unwrap_or(3.0);
    let y_tol = (med_h * 0.65).max(1e-5);
    let r2 = |v: f64| (v * 100.0).round() / 100.0;

    let mut groups: Vec<(f64, Vec<&TextItem>)> = Vec::new();
    for it in sorted {
        if let Some((gy, items)) = groups.last_mut() {
            if (*gy - it.y).abs() <= y_tol {
                items.push(it);
                continue;
            }
        }
        groups.push((it.y, vec![it]));
    }
    let mut rows = Vec::with_capacity(groups.len());
    for (gy, mut items) in groups {
        items.sort_by(|a, b| a.x.total_cmp(&b.x));
        let row_h = items
            .iter()
            .map(|t| t.height.abs())
            .filter(|h| h.is_finite() && *h > 1e-6)
            .fold(med_h, f64::max);
        let col_break_gap = (row_h * 20.0).max(med_h * 15.0).max(1e-3);

        // Split horizontal blocks across wide whitespace gaps so side-by-side frames/views never glue
        let mut start = 0usize;
        for i in 0..items.len() {
            let split_here = if i + 1 < items.len() {
                let ih = items[i].height.abs().max(med_h);
                let est_end = items[i].x + estimate_cad_text_width(&items[i].text, ih, 0.75);
                (items[i + 1].x - est_end) > col_break_gap
            } else {
                true
            };
            if split_here {
                let slice = &items[start..=i];
                let x_min = slice.first().map(|t| t.x).unwrap_or(0.0);
                let x_max = slice.last().map(|t| t.x).unwrap_or(0.0);
                let line = slice
                    .iter()
                    .map(|t| t.text.replace('\n', " "))
                    .collect::<Vec<_>>()
                    .join("  |  ");
                rows.push(TextRowItem {
                    y: r2(gy),
                    x_min: r2(x_min),
                    x_max: r2(x_max),
                    line,
                });
                start = i + 1;
            }
        }
    }
    rows
}

fn extract_vertical_labels_rs(texts: &[TextItem]) -> Vec<VerticalLabelItem> {
    // Collect single-character CJK / letter texts (skip digits/punctuation noise)
    let singles: Vec<&TextItem> = texts
        .iter()
        .filter(|t| {
            let mut chars = t.text.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                ('\u{4E00}'..='\u{9FFF}').contains(&ch) || ch.is_ascii_alphabetic()
            } else {
                false
            }
        })
        .collect();
    if singles.len() < 2 {
        return Vec::new();
    }
    let mut single_hs: Vec<f64> = singles
        .iter()
        .map(|s| s.height.abs())
        .filter(|&h| h.is_finite() && h > 1e-6)
        .collect();
    single_hs.sort_by(f64::total_cmp);
    let med_single_h = single_hs.get(single_hs.len() / 2).copied().unwrap_or(1e-4).max(1e-4);
    let mut used = vec![false; singles.len()];
    let mut out = Vec::new();
    let r2 = |v: f64| (v * 100.0).round() / 100.0;

    for i in 0..singles.len() {
        if used[i] {
            continue;
        }
        let anchor = singles[i];
        let h_ref = anchor.height.abs().max(med_single_h);
        let x_tol = (h_ref * 0.85).max(1e-4);
        // Gather all unused single-char items in the same vertical column
        let mut col_idx: Vec<usize> = vec![i];
        for j in (i + 1)..singles.len() {
            if !used[j] && (singles[j].x - anchor.x).abs() <= x_tol {
                col_idx.push(j);
            }
        }
        if col_idx.len() < 2 {
            continue;
        }
        col_idx.sort_by(|&a, &b| singles[b].y.total_cmp(&singles[a].y));
        // Split column into contiguous vertical runs with consistent spacing
        let mut run: Vec<usize> = vec![col_idx[0]];
        let flush_run = |run: &[usize], used: &mut [bool], out: &mut Vec<VerticalLabelItem>| {
            if run.len() >= 2 {
                let mut label = String::new();
                let mut xmin = f64::INFINITY;
                let mut ymin = f64::INFINITY;
                let mut xmax = f64::NEG_INFINITY;
                let mut ymax = f64::NEG_INFINITY;
                let mut has_cjk = false;
                for &idx in run {
                    let it = singles[idx];
                    if it.text.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)) {
                        has_cjk = true;
                    }
                    label.push_str(&it.text);
                    xmin = xmin.min(it.x);
                    ymin = ymin.min(it.y);
                    xmax = xmax.max(it.x);
                    ymax = ymax.max(it.y);
                }
                if has_cjk && run.len() >= 2 {
                    for &idx in run {
                        used[idx] = true;
                    }
                    out.push(VerticalLabelItem {
                        text: label,
                        x: r2(0.5 * (xmin + xmax)),
                        y: r2(0.5 * (ymin + ymax)),
                        bbox: [r2(xmin), r2(ymin), r2(xmax), r2(ymax)],
                        char_count: run.len(),
                        layer: singles[run[0]].layer.clone(),
                    });
                }
            }
        };
        for &idx in &col_idx[1..] {
            let Some(&last_idx) = run.last() else {
                break;
            };
            let prev = singles[last_idx];
            let cur = singles[idx];
            let dy = (prev.y - cur.y).abs();
            let lh = prev.height.abs().max(cur.height.abs()).max(med_single_h);
            if dy >= lh * 0.25 && dy <= lh * 4.5 {
                run.push(idx);
            } else {
                flush_run(&run, &mut used, &mut out);
                run.clear();
                run.push(idx);
            }
        }
        flush_run(&run, &mut used, &mut out);
    }
    out
}

/// Generic, zero-domain spatial callout clustering for vertically stacked / leader-bar annotations
/// (e.g. two-line equipment callouts split across separate TEXT/MULTILEADER entities or layers).
/// Strictly excludes table cells, title blocks, design notes, single-char vertical labels,
/// and long vertical lists/legends (>= 5 unbarred rows).
#[allow(clippy::too_many_arguments)]
fn extract_callout_clusters_rs(
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    texts: &[TextItem],
    native_tables: &[NativeTableItem],
    grid_tables: &[GridTableItem],
    title_block: Option<&TitleBlockInfo>,
    design_notes: &[DesignNoteBlock],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> Vec<CalloutClusterItem> {
    if texts.len() < 2 {
        return Vec::new();
    }

    // 1. Collect horizontal leader/separator segments: (y_mid, xmin, xmax)
    let mut hsegs: Vec<(f64, f64, f64)> = Vec::new();
    let mut push_seg = |x0: f64, y0: f64, x1: f64, y1: f64| {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return;
        }
        let (rx0, ry0) = if do_rot { rot_xy(x0, y0, cos_a, sin_a) } else { (x0, y0) };
        let (rx1, ry1) = if do_rot { rot_xy(x1, y1, cos_a, sin_a) } else { (x1, y1) };
        let dx = (rx1 - rx0).abs();
        let dy = (ry1 - ry0).abs();
        if dx > 1e-4 && dy <= dx * 0.12 {
            hsegs.push((0.5 * (ry0 + ry1), rx0.min(rx1), rx0.max(rx1)));
        }
    };
    for &e in ents {
        if !entity_is_visible(e, layer_states) {
            continue;
        }
        match e {
            EntityType::Line(l) => push_seg(l.start.x, l.start.y, l.end.x, l.end.y),
            EntityType::LwPolyline(lp) if lp.vertices.len() <= 32 => {
                for w in lp.vertices.windows(2) {
                    push_seg(w[0].location.x, w[0].location.y, w[1].location.x, w[1].location.y);
                }
            }
            EntityType::Polyline2D(p) if p.vertices.len() <= 32 => {
                for w in p.vertices.windows(2) {
                    push_seg(w[0].location.x, w[0].location.y, w[1].location.x, w[1].location.y);
                }
            }
            EntityType::Leader(ld) => {
                for w in ld.vertices.windows(2) {
                    push_seg(w[0].x, w[0].y, w[1].x, w[1].y);
                }
            }
            EntityType::MultiLeader(ml) => {
                for root in &ml.context.leader_roots {
                    let ld = root.landing_distance.abs();
                    if ld > 1e-6 {
                        push_seg(
                            root.connection_point.x,
                            root.connection_point.y,
                            root.connection_point.x + root.direction.x * ld,
                            root.connection_point.y + root.direction.y * ld,
                        );
                    }
                    for line in &root.lines {
                        for w in line.points.windows(2) {
                            push_seg(w[0].x, w[0].y, w[1].x, w[1].y);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    hsegs.sort_by(|a, b| a.0.total_cmp(&b.0));

    extract_callout_clusters_from_parts(
        texts,
        &hsegs,
        native_tables,
        grid_tables,
        title_block,
        design_notes,
    )
}

fn extract_callout_clusters_from_parts(
    texts: &[TextItem],
    hsegs: &[(f64, f64, f64)],
    native_tables: &[NativeTableItem],
    grid_tables: &[GridTableItem],
    title_block: Option<&TitleBlockInfo>,
    design_notes: &[DesignNoteBlock],
) -> Vec<CalloutClusterItem> {
    // 1. Collect exclusion boxes (tables, title block, design notes)
    let mut excl_boxes: Vec<[f64; 4]> = Vec::new();
    for nt in native_tables {
        excl_boxes.push(nt.bbox);
    }
    for gt in grid_tables {
        excl_boxes.push(gt.bbox);
    }
    if let Some(tb) = title_block {
        excl_boxes.push(tb.bbox);
    }
    for dn in design_notes {
        excl_boxes.push(dn.bbox);
    }

    struct Cand<'a> {
        item: &'a TextItem,
        x0: f64,
        x1: f64,
        cx: f64,
        cy: f64,
        h: f64,
    }

    let mut cands: Vec<Cand<'_>> = Vec::new();
    for t in texts {
        if !matches!(t.etype.as_str(), "TEXT" | "MTEXT" | "MULTILEADER" | "ATTRIB") {
            continue;
        }
        let trimmed = t.text.trim();
        let char_len = trimmed.chars().count();
        if char_len < 2 || char_len > 48 || trimmed.lines().count() > 2 {
            continue;
        }
        let h = t.height.abs();
        if !h.is_finite() || h <= 1e-6 {
            continue;
        }
        let cx = if t.cx.is_finite() { t.cx } else { t.x };
        let cy = if t.cy.is_finite() { t.cy } else { t.y };
        let margin = 0.5 * h;
        let excluded = excl_boxes.iter().any(|b| {
            cx >= b[0] - margin
                && cx <= b[2] + margin
                && cy >= b[1] - margin
                && cy <= b[3] + margin
        });
        if excluded {
            continue;
        }
        let est_w = estimate_cad_text_width(trimmed, h, 0.78).max(h);
        cands.push(Cand {
            item: t,
            x0: cx - 0.5 * est_w,
            x1: cx + 0.5 * est_w,
            cx,
            cy,
            h,
        });
    }
    if cands.len() < 2 {
        return Vec::new();
    }

    // Sort top-to-bottom (cy desc), then left-to-right (cx asc)
    cands.sort_by(|a, b| b.cy.total_cmp(&a.cy).then_with(|| a.cx.total_cmp(&b.cx)));

    let has_bar_between = |u: &Cand<'_>, l: &Cand<'_>, h: f64| -> bool {
        if u.item.etype == "MULTILEADER" {
            return true;
        }
        if hsegs.is_empty() {
            return false;
        }
        let y_lo = l.cy - 0.25 * h;
        let y_hi = u.cy + 0.25 * h;
        let x_lo = u.x0.min(l.x0) - h;
        let x_hi = u.x1.max(l.x1) + h;
        let start = hsegs.partition_point(|s| s.0 < y_lo);
        for &(sy, sx0, sx1) in &hsegs[start..] {
            if sy > y_hi {
                break;
            }
            let seg_len = sx1 - sx0;
            if seg_len < 1.2 * h || seg_len > 35.0 * h {
                continue;
            }
            let ov = sx1.min(x_hi) - sx0.max(x_lo);
            if ov >= 0.8 * h {
                return true;
            }
        }
        false
    };

    let n = cands.len();
    // For each upper candidate, find best single lower neighbor: (lower_idx, dy, has_bar)
    let mut best_child: Vec<Option<(usize, f64, bool)>> = vec![None; n];
    // For each lower candidate, track best single upper parent so chains never branch
    let mut best_parent: Vec<Option<(usize, f64, bool)>> = vec![None; n];

    for i in 0..n {
        let u = &cands[i];
        let max_scan_dy = 3.5 * (u.h * 1.85);
        let mut chosen: Option<(usize, f64, f64, bool)> = None; // (j, dy, dx_center, has_bar)
        for j in (i + 1)..n {
            let l = &cands[j];
            // A MULTILEADER carries its own leader arrow and starts a new callout;
            // it must never be absorbed as a lower continuation line under an upper text.
            if l.item.etype == "MULTILEADER" {
                continue;
            }
            let dy = u.cy - l.cy;
            if dy > max_scan_dy {
                break;
            }
            let h_min = u.h.min(l.h);
            let h_max = u.h.max(l.h);
            if h_max > h_min * 1.85 {
                continue;
            }
            let h = 0.5 * (u.h + l.h);
            if dy < 0.85 * h || dy > 3.25 * h {
                continue;
            }

            // Horizontal alignment / X-span overlap check
            let overlap = u.x1.min(l.x1) - u.x0.max(l.x0);
            let min_w = (u.x1 - u.x0).min(l.x1 - l.x0).max(h);
            let overlap_ok = overlap >= 0.30 * min_w;
            let left_ok = (u.item.x - l.item.x).abs() <= 1.2 * h;
            let center_ok = (u.cx - l.cx).abs() <= 1.4 * h;
            if !(overlap_ok || left_ok || center_ok) {
                continue;
            }

            let bar = has_bar_between(u, l, h);
            let max_dy = if bar { 3.25 * h } else { 1.95 * h };
            if dy > max_dy {
                continue;
            }

            let dx_c = (u.cx - l.cx).abs();
            let replace = match chosen {
                None => true,
                Some((_, c_dy, c_dx, _)) => {
                    dy < c_dy - 0.1 * h || ((dy - c_dy).abs() <= 0.1 * h && dx_c < c_dx)
                }
            };
            if replace {
                chosen = Some((j, dy, dx_c, bar));
            }
        }
        if let Some((j, dy, _, bar)) = chosen {
            // Ensure no third horizontally-overlapping candidate sits strictly between u and l
            let blocked = ((i + 1)..j).any(|k| {
                let m = &cands[k];
                let ov_u = m.x1.min(u.x1) - m.x0.max(u.x0);
                let ov_l = m.x1.min(cands[j].x1) - m.x0.max(cands[j].x0);
                ov_u > 0.0 && ov_l > 0.0
            });
            if !blocked {
                let accept_parent = match best_parent[j] {
                    None => true,
                    Some((_, p_dy, _)) => dy < p_dy,
                };
                if accept_parent {
                    if let Some((old_i, _, _)) = best_parent[j] {
                        best_child[old_i] = None;
                    }
                    best_parent[j] = Some((i, dy, bar));
                    best_child[i] = Some((j, dy, bar));
                }
            }
        }
    }

    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let mut visited = vec![false; n];
    let mut out = Vec::new();
    for i in 0..n {
        if visited[i] || best_parent[i].is_some() || best_child[i].is_none() {
            continue;
        }
        let mut chain = vec![i];
        let mut cur = i;
        let mut chain_has_bar = false;
        while let Some((nxt, _, bar)) = best_child[cur] {
            if visited[nxt] || chain.len() >= 16 {
                break;
            }
            if bar {
                chain_has_bar = true;
            }
            chain.push(nxt);
            cur = nxt;
        }
        for &idx in &chain {
            visited[idx] = true;
        }
        // Reject long vertical lists/legends (>= 5 unbarred rows)
        if chain.len() < 2 || chain.len() > 4 {
            continue;
        }
        // Skip duplicate identical 2-line stacks with no leader bar
        if chain.len() == 2
            && !chain_has_bar
            && cands[chain[0]].item.text.trim() == cands[chain[1]].item.text.trim()
        {
            continue;
        }

        let mut lines = Vec::with_capacity(chain.len());
        let mut handles = Vec::new();
        let mut layers = Vec::new();
        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        for &idx in &chain {
            let c = &cands[idx];
            let cleaned = c.item.text.trim().replace('\n', " ");
            lines.push(cleaned);
            if let Some(h) = &c.item.handle {
                handles.push(h.clone());
            }
            if !layers.iter().any(|l: &String| l == &c.item.layer) {
                layers.push(c.item.layer.clone());
            }
            xmin = xmin.min(c.x0);
            xmax = xmax.max(c.x1);
            ymin = ymin.min(c.cy - 0.5 * c.h);
            ymax = ymax.max(c.cy + 0.5 * c.h);
        }
        let text = lines.join(" ");
        out.push(CalloutClusterItem {
            text,
            lines,
            x: r2(0.5 * (xmin + xmax)),
            y: r2(0.5 * (ymin + ymax)),
            bbox: [r2(xmin), r2(ymin), r2(xmax), r2(ymax)],
            handles,
            layers,
            has_leader_bar: chain_has_bar,
        });
    }
    out
}

/// Cell-face orthogonal grid table extractor (1-to-1 aligned with Old `geometry.py`,
/// working on >=3 MB big drawings too and preserving merged-cell `rowspan`/`colspan`!).
#[allow(clippy::too_many_arguments)]
fn extract_grid_tables_rs(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    texts: &[TextItem],
    native_tables: &[NativeTableItem],
    smart_bbox: Option<&BBoxDict>,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> (Vec<GridTableItem>, usize, bool, Option<String>) {
    if texts.is_empty() {
        return (Vec::new(), 0, false, Some("no_texts".to_string()));
    }
    use rstar::primitives::{GeomWithData, Rectangle};
    use rstar::{RTree, AABB};

    let mut hs: Vec<f64> = texts
        .iter()
        .map(|t| t.height.abs())
        .filter(|&h| h.is_finite() && h > 1e-6)
        .collect();
    hs.sort_by(|a, b| a.total_cmp(b));
    let sheet_ref = smart_bbox
        .map(|b| b.width.max(b.height))
        .unwrap_or(1000.0)
        .max(1e-6);
    let med_th = if hs.is_empty() {
        (sheet_ref * 0.003).max(1e-4)
    } else {
        hs[hs.len() / 2]
    };
    let min_seg_len = (med_th * 0.45).max(1e-5);

    // On massive terrain/plan drawings (>20k entities), pre-filter orthogonal segments by proximity
    // to extracted texts so 400k+ distant contour lines cannot exhaust the segment budget before
    // reaching parameter tables and title blocks at the end of the DWG.
    let text_tree_opt: Option<(RTree<[f64; 2]>, f64, f64)> = if ents.len() > 20_000 {
        let pts: Vec<[f64; 2]> = texts.iter().map(|t| [t.x, t.y]).collect();
        let pad = (med_th * 16.0).max(sheet_ref * 0.04);
        Some((RTree::bulk_load(pts), pad, min_seg_len))
    } else {
        None
    };

    // (p0, p1, is_horizontal) + non-orthogonal straight segments for rotated table discovery
    let mut ortho_segs: Vec<((f64, f64), (f64, f64), bool)> = Vec::new();
    let mut oblique_segs: Vec<((f64, f64), (f64, f64))> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn collect_ortho_recursive(
        doc: &CadDocument,
        e: &EntityType,
        layer_states: &HashMap<String, LayerState>,
        parent_mat: [f64; 6],
        parent_layer: &str,
        default_min_len: f64,
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        depth: usize,
        stack: &mut Vec<String>,
        text_filter: Option<(&RTree<[f64; 2]>, f64, f64)>,
        out: &mut Vec<((f64, f64), (f64, f64), bool)>,
        out_oblique: &mut Vec<((f64, f64), (f64, f64))>,
    ) {
        if depth > MAX_BLOCK_DEPTH || out.len() >= 120_000 {
            return;
        }
        let raw_ly = &e.common().layer;
        let eff_ly = if depth > 0 && (raw_ly.is_empty() || raw_ly == "0") && !parent_layer.is_empty() {
            parent_layer
        } else {
            raw_ly.as_str()
        };
        if e.common().invisible
            || !layer_states
                .get(&eff_ly.to_ascii_lowercase())
                .map(|ls| ls.visible)
                .unwrap_or(true)
        {
            return;
        }
        let min_len = text_filter.map(|(_, _, ml)| ml).unwrap_or(default_min_len);
        let xf = |lx: f64, ly: f64| -> (f64, f64) {
            let wx = parent_mat[0] * lx + parent_mat[1] * ly + parent_mat[4];
            let wy = parent_mat[2] * lx + parent_mat[3] * ly + parent_mat[5];
            if do_rot {
                rot_xy(wx, wy, cos_a, sin_a)
            } else {
                (wx, wy)
            }
        };
        let mut push_seg = |p0: (f64, f64), p1: (f64, f64)| {
            let dx = (p1.0 - p0.0).abs();
            let dy = (p1.1 - p0.1).abs();
            let len = dx.hypot(dy);
            if len < min_len {
                return;
            }
            let is_h = dy <= len * 0.015 && dx >= min_len;
            let is_v = !is_h && dx <= len * 0.015 && dy >= min_len;
            if let Some((ttree, pad, _)) = text_filter {
                let env = AABB::from_corners(
                    [p0.0.min(p1.0) - pad, p0.1.min(p1.1) - pad],
                    [p0.0.max(p1.0) + pad, p0.1.max(p1.1) + pad],
                );
                if ttree.locate_in_envelope_intersecting(env).next().is_none() {
                    return;
                }
            }
            if !is_h && !is_v {
                if out_oblique.len() < 120_000 {
                    out_oblique.push((p0, p1));
                }
                return;
            }
            if is_h {
                let y = 0.5 * (p0.1 + p1.1);
                out.push(((p0.0.min(p1.0), y), (p0.0.max(p1.0), y), true));
            } else {
                let x = 0.5 * (p0.0 + p1.0);
                out.push(((x, p0.1.min(p1.1)), (x, p0.1.max(p1.1)), false));
            }
        };
        match e {
            EntityType::Line(ln) => {
                push_seg(xf(ln.start.x, ln.start.y), xf(ln.end.x, ln.end.y));
            }
            EntityType::LwPolyline(lp) => {
                let n = lp.vertices.len();
                if n >= 2 && (text_filter.is_none() || n <= 16) {
                    let count = if lp.is_closed { n } else { n - 1 };
                    for i in 0..count {
                        let v0 = &lp.vertices[i];
                        let v1 = &lp.vertices[(i + 1) % n];
                        if v0.bulge.abs() > 0.05 {
                            continue;
                        }
                        let (ox0, oy0) = ocs_xy(lp.normal.z, v0.location.x, v0.location.y);
                        let (ox1, oy1) = ocs_xy(lp.normal.z, v1.location.x, v1.location.y);
                        push_seg(xf(ox0, oy0), xf(ox1, oy1));
                    }
                }
            }
            EntityType::Polyline2D(p2) => {
                let n = p2.vertices.len();
                if n >= 2 && (text_filter.is_none() || n <= 16) {
                    let count = if p2.flags.is_closed() { n } else { n - 1 };
                    for i in 0..count {
                        let v0 = &p2.vertices[i];
                        let v1 = &p2.vertices[(i + 1) % n];
                        let (ox0, oy0) = ocs_xy(p2.normal.z, v0.location.x, v0.location.y);
                        let (ox1, oy1) = ocs_xy(p2.normal.z, v1.location.x, v1.location.y);
                        push_seg(xf(ox0, oy0), xf(ox1, oy1));
                    }
                }
            }
            EntityType::Insert(ins) => {
                if check_block_expand(depth, &ins.block_name, stack) != BlockExpandGuard::Allow {
                    return;
                }
                if let Some(br) = doc.block_records.get(&ins.block_name) {
                    if br.entity_handles.len() <= 4000 {
                        let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                        let gcr = ins.rotation.cos();
                        let gsr = ins.rotation.sin();
                        let sx = mir * ins.x_scale();
                        let sy = ins.y_scale();
                        let eff_rot = mir * ins.rotation;
                        let cr = eff_rot.cos();
                        let sr = eff_rot.sin();
                        let bp = br.base_point;
                        let la = cr * sx;
                        let lb = -sr * sy;
                        let lc = sr * sx;
                        let ld = cr * sy;
                        let [pa, pb, pc, pd, ptx, pty] = parent_mat;
                        let rows = (ins.row_count.max(1) as usize).min(200);
                        let cols = (ins.column_count.max(1) as usize).min(200);
                        stack.push(ins.block_name.clone());
                        for r in 0..rows {
                            for c in 0..cols {
                                if r * cols + c >= 2500 {
                                    break;
                                }
                                let gx = (c as f64) * ins.column_spacing;
                                let gy = (r as f64) * ins.row_spacing;
                                let ix = mir * (ins.insert_point.x + gx * gcr - gy * gsr);
                                let iy = ins.insert_point.y + gx * gsr + gy * gcr;
                                let ltx = ix - (la * bp.x + lb * bp.y);
                                let lty = iy - (lc * bp.x + ld * bp.y);
                                let next_mat = [
                                    pa * la + pb * lc,
                                    pa * lb + pb * ld,
                                    pc * la + pd * lc,
                                    pc * lb + pd * ld,
                                    pa * ltx + pb * lty + ptx,
                                    pc * ltx + pd * lty + pty,
                                ];
                                for &bh in &br.entity_handles {
                                    if let Some(be) = doc.get_entity(bh) {
                                        collect_ortho_recursive(
                                            doc,
                                            be,
                                            layer_states,
                                            next_mat,
                                            eff_ly,
                                            default_min_len,
                                            do_rot,
                                            cos_a,
                                            sin_a,
                                            depth + 1,
                                            stack,
                                            text_filter,
                                            out,
                                            out_oblique,
                                        );
                                    }
                                }
                            }
                        }
                        stack.pop();
                    }
                }
            }
            _ => {}
        }
    }

    let tf_ref = text_tree_opt.as_ref().map(|(t, p, ml)| (t, *p, *ml));
    let mut ortho_stack: Vec<String> = Vec::new();
    for &e in ents {
        collect_ortho_recursive(
            doc,
            e,
            layer_states,
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            "",
            min_seg_len,
            do_rot,
            cos_a,
            sin_a,
            0,
            &mut ortho_stack,
            tf_ref,
            &mut ortho_segs,
            &mut oblique_segs,
        );
    }
    if ortho_segs.len() < 6 && oblique_segs.len() < 6 {
        return (Vec::new(), 0, false, None);
    }

    fn build_from_ortho(
        ortho_segs: &[((f64, f64), (f64, f64), bool)],
        texts: &[TextItem],
        native_tables: &[NativeTableItem],
        smart_bbox: Option<&BBoxDict>,
        med_th: f64,
    ) -> Vec<GridTableItem> {
        if ortho_segs.len() < 6 {
            return Vec::new();
        }

    // Sheet extents for outer-border face discarding
    let mut s_xmin = f64::INFINITY;
    let mut s_ymin = f64::INFINITY;
    let mut s_xmax = f64::NEG_INFINITY;
    let mut s_ymax = f64::NEG_INFINITY;
    let mut lens = Vec::with_capacity(ortho_segs.len());
    for &(a, b, _) in ortho_segs {
        s_xmin = s_xmin.min(a.0).min(b.0);
        s_ymin = s_ymin.min(a.1).min(b.1);
        s_xmax = s_xmax.max(a.0).max(b.0);
        s_ymax = s_ymax.max(a.1).max(b.1);
        lens.push((b.0 - a.0).hypot(b.1 - a.1));
    }
    for t in texts {
        s_xmin = s_xmin.min(t.x);
        s_ymin = s_ymin.min(t.y);
        s_xmax = s_xmax.max(t.x);
        s_ymax = s_ymax.max(t.y);
    }
    let raw_sheet_w = (s_xmax - s_xmin)
        .max(smart_bbox.map(|b| b.width).unwrap_or(0.0))
        .max(1e-6);
    let raw_sheet_h = (s_ymax - s_ymin)
        .max(smart_bbox.map(|b| b.height).unwrap_or(0.0))
        .max(1e-6);
    let raw_sheet_area = raw_sheet_w * raw_sheet_h;
    lens.sort_by(|a, b| a.total_cmp(b));
    let p10_len = lens[lens.len() / 10];
    let max_snap = (raw_sheet_w.max(raw_sheet_h) * 0.002).max(med_th * 0.6).max(1e-5);
    let snap_tol = (p10_len * 0.025).clamp(1e-6, max_snap);

    // Connected components of orthogonal segments via R*-tree
    let n_segs = ortho_segs.len();
    let seg_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = ortho_segs
        .iter()
        .enumerate()
        .map(|(i, &(a, b, _))| {
            GeomWithData::new(
                Rectangle::from_corners([a.0.min(b.0), a.1.min(b.1)], [a.0.max(b.0), a.1.max(b.1)]),
                i,
            )
        })
        .collect();
    let seg_tree = RTree::bulk_load(seg_items);

    let mut parent: Vec<usize> = (0..n_segs).collect();
    fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    for (i, &(a, b, _)) in ortho_segs.iter().enumerate() {
        let env = AABB::from_corners(
            [a.0.min(b.0) - snap_tol, a.1.min(b.1) - snap_tol],
            [a.0.max(b.0) + snap_tol, a.1.max(b.1) + snap_tol],
        );
        for cand in seg_tree.locate_in_envelope_intersecting(env) {
            let j = cand.data;
            if j > i {
                let ri = uf_find(&mut parent, i);
                let rj = uf_find(&mut parent, j);
                if ri != rj {
                    parent[ri] = rj;
                }
            }
        }
    }
    let mut seg_comps: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..n_segs {
        let r = uf_find(&mut parent, i);
        seg_comps.entry(r).or_default().push(i);
    }

    // Polygonize each component into rectangular cell faces!
    let mut raw_cells: Vec<(f64, f64, f64, f64, f64)> = Vec::new(); // (x0, y0, x1, y1, area)
    for (_root, idxs) in &seg_comps {
        if idxs.len() < 6 || idxs.len() > 8_000 {
            continue;
        }
        let n_h = idxs.iter().filter(|&&i| ortho_segs[i].2).count();
        let n_v = idxs.len() - n_h;
        if n_h < 3 || n_v < 3 {
            continue;
        }
        let mut bx0 = f64::INFINITY;
        let mut by0 = f64::INFINITY;
        let mut bx1 = f64::NEG_INFINITY;
        let mut by1 = f64::NEG_INFINITY;
        let mut comp_segs = Vec::with_capacity(idxs.len());
        for &i in idxs {
            let (a, b, _) = ortho_segs[i];
            bx0 = bx0.min(a.0).min(b.0);
            by0 = by0.min(a.1).min(b.1);
            bx1 = bx1.max(a.0).max(b.0);
            by1 = by1.max(a.1).max(b.1);
            comp_segs.push((a, b));
        }
        let comp_span = (bx1 - bx0).max(by1 - by0).max(1e-6);
        let t_margin = (med_th * 0.6).max(comp_span * 0.005);
        let texts_in = texts
            .iter()
            .filter(|t| {
                t.x >= bx0 - t_margin
                    && t.x <= bx1 + t_margin
                    && t.y >= by0 - t_margin
                    && t.y <= by1 + t_margin
            })
            .count();
        if texts_in < 2 {
            continue;
        }
        let comp_snap = (comp_span * 0.0025).clamp(snap_tol, (med_th * 0.8).max(comp_span * 0.01));
        let cycles = crate::scene_ir::extract_cycles_from_point_segments(&comp_segs, comp_snap);
        for poly in cycles {
            let area = crate::scene_ir::contour_signed_area(&poly).abs();
            if area <= 0.0 {
                continue;
            }
            let mut cx0 = f64::INFINITY;
            let mut cy0 = f64::INFINITY;
            let mut cx1 = f64::NEG_INFINITY;
            let mut cy1 = f64::NEG_INFINITY;
            for p in &poly {
                cx0 = cx0.min(p[0]);
                cy0 = cy0.min(p[1]);
                cx1 = cx1.max(p[0]);
                cy1 = cy1.max(p[1]);
            }
            let cw = cx1 - cx0;
            let ch = cy1 - cy0;
            if cw.min(ch) <= snap_tol * 2.0 {
                continue;
            }
            if area / (cw * ch).max(1e-9) < 0.90 {
                continue;
            }
            raw_cells.push((cx0, cy0, cx1, cy1, area));
        }
    }
    if raw_cells.len() < 4 {
        return Vec::new();
    }

    // Discard giant outer sheet border faces against full raw sheet bbox (detaches titleblocks from outer frame)
    let mut sorted_areas: Vec<f64> = raw_cells.iter().map(|c| c.4).collect();
    sorted_areas.sort_by(|a, b| a.total_cmp(b));
    let med_area = sorted_areas[sorted_areas.len() / 2];
    let is_giant_void_cell = |cw: f64, ch: f64, area: f64| -> bool {
        cw > raw_sheet_w * 0.45
            && ch > raw_sheet_h * 0.40
            && (area > med_area * 3.0 || (cw > raw_sheet_w * 0.65 && ch > raw_sheet_h * 0.65))
    };
    let has_sheet_void = raw_cells
        .iter()
        .any(|&(x0, y0, x1, y1, area)| is_giant_void_cell(x1 - x0, y1 - y0, area));
    let has_ext = seg_comps.len() > 1
        || !native_tables.is_empty()
        || has_sheet_void
        || (sorted_areas[sorted_areas.len() - 1] > raw_sheet_area * 0.18
            && sorted_areas[sorted_areas.len() - 1] > med_area * 6.0);

    let cell_has_any_text = |cx0: f64, cy0: f64, cx1: f64, cy1: f64| -> bool {
        let pad = (med_th * 0.5).max(1e-4);
        texts.iter().any(|t| {
            t.cx >= cx0 - pad && t.cx <= cx1 + pad && t.cy >= cy0 - pad && t.cy <= cy1 + pad
        })
    };

    let mut cell_boxes: Vec<(f64, f64, f64, f64)> = Vec::new();
    for (cx0, cy0, cx1, cy1, area) in raw_cells {
        let cw = cx1 - cx0;
        let ch = cy1 - cy0;
        // 1. Interior sheet-sized void rectangle
        if is_giant_void_cell(cw, ch, area) {
            continue;
        }
        // 2. Thin double-border outer frame margin strips (only when outer sheet void exists or strip is an empty perimeter frame)
        let is_thin_strip = (cw > raw_sheet_w * 0.55 && cw / ch.max(1e-6) > 10.0)
            || (ch > raw_sheet_h * 0.55 && ch / cw.max(1e-6) > 10.0);
        let is_empty_perimeter_strip = ((cw > raw_sheet_w * 0.80 && cw / ch.max(1e-6) > 15.0)
            || (ch > raw_sheet_h * 0.80 && ch / cw.max(1e-6) > 15.0))
            && !cell_has_any_text(cx0, cy0, cx1, cy1);
        if (has_sheet_void && is_thin_strip) || is_empty_perimeter_strip {
            continue;
        }
        // 3. Oversized sheet-background cell when external structures exist
        if has_ext && area > raw_sheet_area * 0.18 && area > med_area * 4.0 {
            continue;
        }
        cell_boxes.push((cx0, cy0, cx1, cy1));
    }
    if cell_boxes.len() < 4 {
        return Vec::new();
    }

    // Group adjacent cells into individual tables
    let min_cell_dim = cell_boxes
        .iter()
        .map(|b| (b.2 - b.0).min(b.3 - b.1))
        .fold(f64::INFINITY, f64::min);
    let cell_buf = (min_cell_dim * 0.15)
        .max(snap_tol * 2.0)
        .min((med_th * 0.8).max(min_cell_dim * 0.25));
    let nc = cell_boxes.len();
    let cell_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = cell_boxes
        .iter()
        .enumerate()
        .map(|(i, &(x0, y0, x1, y1))| GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), i))
        .collect();
    let cell_tree = RTree::bulk_load(cell_items);
    let mut c_parent: Vec<usize> = (0..nc).collect();
    for (i, &(x0, y0, x1, y1)) in cell_boxes.iter().enumerate() {
        let env = AABB::from_corners([x0 - cell_buf, y0 - cell_buf], [x1 + cell_buf, y1 + cell_buf]);
        for cand in cell_tree.locate_in_envelope_intersecting(env) {
            let j = cand.data;
            if j > i {
                let ri = uf_find(&mut c_parent, i);
                let rj = uf_find(&mut c_parent, j);
                if ri != rj {
                    c_parent[ri] = rj;
                }
            }
        }
    }
    let mut tbl_comps: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..nc {
        let r = uf_find(&mut c_parent, i);
        tbl_comps.entry(r).or_default().push(i);
    }

    let cluster_coords = |mut vals: Vec<f64>, tol: f64| -> Vec<f64> {
        vals.sort_by(|a, b| a.total_cmp(b));
        let mut out: Vec<f64> = Vec::new();
        for v in vals {
            if let Some(last) = out.last_mut() {
                if (v - *last).abs() <= tol {
                    *last = 0.5 * (*last + v);
                    continue;
                }
            }
            out.push(v);
        }
        out
    };
    let nearest_idx = |val: f64, edges: &[f64]| -> usize {
        edges
            .iter()
            .enumerate()
            .min_by(|a, b| (a.1 - val).abs().total_cmp(&(b.1 - val).abs()))
            .map(|(i, _)| i)
            .unwrap_or(0)
    };
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let mut tables_out = Vec::new();

    // Split off internal drawing-frame cavities inside each connected component purely by
    // local component geometry (no full-sheet bbox dependency and no text-keyword blacklists).
    let mut clean_comps: Vec<Vec<usize>> = Vec::with_capacity(tbl_comps.len());
    for (_root, comp) in tbl_comps {
        if comp.len() < 4 {
            continue;
        }
        let mut ctx0 = f64::INFINITY;
        let mut cty0 = f64::INFINITY;
        let mut ctx1 = f64::NEG_INFINITY;
        let mut cty1 = f64::NEG_INFINITY;
        let mut careas: Vec<f64> = Vec::with_capacity(comp.len());
        for &ci in &comp {
            let (x0, y0, x1, y1) = cell_boxes[ci];
            ctx0 = ctx0.min(x0);
            cty0 = cty0.min(y0);
            ctx1 = ctx1.max(x1);
            cty1 = cty1.max(y1);
            careas.push(((x1 - x0) * (y1 - y0)).max(0.0));
        }
        careas.sort_by(|a, b| a.total_cmp(b));
        let comp_med_area = careas[careas.len() / 2];
        let comp_w = (ctx1 - ctx0).max(1e-9);
        let comp_h = (cty1 - cty0).max(1e-9);
        let comp_area = comp_w * comp_h;

        let mut drop_idx: HashSet<usize> = HashSet::new();
        for &ci in &comp {
            let (x0, y0, x1, y1) = cell_boxes[ci];
            let cw = (x1 - x0).max(0.0);
            let ch = (y1 - y0).max(0.0);
            let ca = cw * ch;
            if ca >= 0.45 * comp_area {
                let is_huge_vs_peers = ca >= 4.0 * comp_med_area;
                let has_scattered_texts = if is_huge_vs_peers {
                    false
                } else {
                    let tpad = (med_th * 0.25).max(1e-4);
                    texts
                        .iter()
                        .filter(|t| {
                            t.cx >= x0 + tpad
                                && t.cx <= x1 - tpad
                                && t.cy >= y0 + tpad
                                && t.cy <= y1 - tpad
                        })
                        .take(4)
                        .count()
                        >= 4
                };
                if is_huge_vs_peers || has_scattered_texts {
                    drop_idx.insert(ci);
                }
            }
        }
        if drop_idx.is_empty() {
            clean_comps.push(comp);
            continue;
        }
        let mut surviving: Vec<usize> = Vec::with_capacity(comp.len());
        for &ci in &comp {
            if drop_idx.contains(&ci) {
                continue;
            }
            let (x0, y0, x1, y1) = cell_boxes[ci];
            let cw = (x1 - x0).max(0.0);
            let ch = (y1 - y0).max(0.0);
            let is_comp_strip = (cw > comp_w * 0.55 && cw / ch.max(1e-6) > 10.0)
                || (ch > comp_h * 0.55 && ch / cw.max(1e-6) > 10.0);
            if is_comp_strip && !cell_has_any_text(x0, y0, x1, y1) {
                continue;
            }
            surviving.push(ci);
        }
        if surviving.len() < 4 {
            continue;
        }
        let s_min_dim = surviving
            .iter()
            .map(|&ci| {
                (cell_boxes[ci].2 - cell_boxes[ci].0).min(cell_boxes[ci].3 - cell_boxes[ci].1)
            })
            .fold(f64::INFINITY, f64::min);
        let s_buf = (s_min_dim * 0.15)
            .max(snap_tol * 2.0)
            .min((med_th * 0.8).max(s_min_dim * 0.25));
        let mut sub_parent: Vec<usize> = (0..surviving.len()).collect();
        for a in 0..surviving.len() {
            let (ax0, ay0, ax1, ay1) = cell_boxes[surviving[a]];
            for b in (a + 1)..surviving.len() {
                let (bx0, by0, bx1, by1) = cell_boxes[surviving[b]];
                if ax0 - s_buf <= bx1
                    && ax1 + s_buf >= bx0
                    && ay0 - s_buf <= by1
                    && ay1 + s_buf >= by0
                {
                    let ra = uf_find(&mut sub_parent, a);
                    let rb = uf_find(&mut sub_parent, b);
                    if ra != rb {
                        sub_parent[ra] = rb;
                    }
                }
            }
        }
        let mut sub_map: HashMap<usize, Vec<usize>> = HashMap::new();
        for a in 0..surviving.len() {
            let r = uf_find(&mut sub_parent, a);
            sub_map.entry(r).or_default().push(surviving[a]);
        }
        for (_, sc) in sub_map {
            if sc.len() >= 4 {
                clean_comps.push(sc);
            }
        }
    }

    for comp in clean_comps {
        if comp.len() < 4 {
            continue;
        }
        let mut tx0 = f64::INFINITY;
        let mut ty0 = f64::INFINITY;
        let mut tx1 = f64::NEG_INFINITY;
        let mut ty1 = f64::NEG_INFINITY;
        let mut min_cw = f64::INFINITY;
        let mut min_ch = f64::INFINITY;
        for &ci in &comp {
            let (x0, y0, x1, y1) = cell_boxes[ci];
            tx0 = tx0.min(x0);
            ty0 = ty0.min(y0);
            tx1 = tx1.max(x1);
            ty1 = ty1.max(y1);
            min_cw = min_cw.min(x1 - x0);
            min_ch = min_ch.min(y1 - y0);
        }
        let tw = tx1 - tx0;
        let th = ty1 - ty0;
        if tw <= 1e-3 || th <= 1e-3 || tw.max(th) / tw.min(th).max(1e-6) > 15.0 {
            continue;
        }
        // Skip if overlaps native ACAD_TABLE
        let overlaps_native = native_tables.iter().any(|nt| {
            let ix0 = tx0.max(nt.bbox[0]);
            let iy0 = ty0.max(nt.bbox[1]);
            let ix1 = tx1.min(nt.bbox[2]);
            let iy1 = ty1.min(nt.bbox[3]);
            if ix1 <= ix0 || iy1 <= iy0 {
                return false;
            }
            let inter = (ix1 - ix0) * (iy1 - iy0);
            let uni = tw * th
                + (nt.bbox[2] - nt.bbox[0]).max(0.0) * (nt.bbox[3] - nt.bbox[1]).max(0.0)
                - inter;
            inter / uni.max(1e-6) > 0.45
        });
        if overlaps_native {
            continue;
        }

        // Assign each text inside table bbox to at most ONE cell using its TRUE visual center (cx, cy)
        // so left-aligned texts whose insertion anchor slightly touches a vertical border never shift left!
        let pad = (min_cw.min(min_ch) * 0.15)
            .clamp((med_th * 0.2).max(1e-5), (min_cw.min(min_ch) * 0.35).max(med_th * 1.5));
        let mut cell_txts: Vec<Vec<&TextItem>> = vec![Vec::new(); comp.len()];
        let mut unassigned_in_tbl: Vec<&TextItem> = Vec::new();
        for t in texts {
            if t.cx < tx0 - pad || t.cx > tx1 + pad || t.cy < ty0 - pad || t.cy > ty1 + pad {
                continue;
            }
            let mut chosen: Option<usize> = None;
            for (li, &ci) in comp.iter().enumerate() {
                let (x0, y0, x1, y1) = cell_boxes[ci];
                if t.cx >= x0 && t.cx <= x1 && t.cy >= y0 && t.cy <= y1 {
                    chosen = Some(li);
                    break;
                }
            }
            if chosen.is_none() {
                let mut best_d = f64::INFINITY;
                for (li, &ci) in comp.iter().enumerate() {
                    let (x0, y0, x1, y1) = cell_boxes[ci];
                    if t.cx >= x0 - pad && t.cx <= x1 + pad && t.cy >= y0 - pad && t.cy <= y1 + pad {
                        let dx = (x0 - t.cx).max(0.0).max(t.cx - x1);
                        let dy = (y0 - t.cy).max(0.0).max(t.cy - y1);
                        let d = dx.hypot(dy);
                        if d < best_d {
                            best_d = d;
                            chosen = Some(li);
                        }
                    }
                }
            }
            if let Some(li) = chosen {
                cell_txts[li].push(t);
            } else {
                unassigned_in_tbl.push(t);
            }
        }
        let populated = cell_txts.iter().filter(|v| !v.is_empty()).count();
        if populated + unassigned_in_tbl.len() < 2 {
            continue;
        }

        let x_tol = (min_cw * 0.12).max(snap_tol * 2.0);
        let y_tol = (min_ch * 0.12).max(snap_tol * 2.0);
        let mut xs_raw = Vec::with_capacity(comp.len() * 2);
        let mut ys_raw = Vec::with_capacity(comp.len() * 2);
        for &ci in &comp {
            let (x0, y0, x1, y1) = cell_boxes[ci];
            xs_raw.push(x0);
            xs_raw.push(x1);
            ys_raw.push(y0);
            ys_raw.push(y1);
        }
        let x_edges = cluster_coords(xs_raw, x_tol);
        let mut y_edges = cluster_coords(ys_raw, y_tol);
        y_edges.reverse(); // top-to-bottom!
        if x_edges.len() < 3 || y_edges.len() < 3 || y_edges.len() > 2000 || x_edges.len() > 200 {
            continue;
        }
        let n_rows = y_edges.len() - 1;
        let n_cols = x_edges.len() - 1;
        let tbl_area = (tw * th).max(1e-9);
        let mut grid: Vec<Vec<String>> = vec![vec![String::new(); n_cols]; n_rows];
        let mut covered: Vec<Vec<bool>> = vec![vec![false; n_cols]; n_rows];
        let mut cells_meta: Vec<GridCellItem> = Vec::new();

        for (li, &ci) in comp.iter().enumerate() {
            let (x0, y0, x1, y1) = cell_boxes[ci];
            let c0 = nearest_idx(x0, &x_edges).min(n_cols - 1);
            let c1 = nearest_idx(x1, &x_edges).max(c0 + 1).min(n_cols);
            let r0 = nearest_idx(y1, &y_edges).min(n_rows - 1);
            let r1 = nearest_idx(y0, &y_edges).max(r0 + 1).min(n_rows);
            for rr in r0..r1 {
                for cc in c0..c1 {
                    covered[rr][cc] = true;
                }
            }
            let items = &mut cell_txts[li];
            if !items.is_empty() {
                let txt = join_cell_texts_rs(items);
                let rowspan = r1 - r0;
                let colspan = c1 - c0;
                grid[r0][c0] = txt.clone();
                // Inherit vertically merged data-column cells downward (matches ACAD_TABLE behavior,
                // while skipping multi-column title-block center banners where colspan > 1)
                if rowspan > 1 && colspan == 1 {
                    for rr in (r0 + 1)..r1 {
                        if grid[rr][c0].is_empty() {
                            grid[rr][c0] = txt.clone();
                        }
                    }
                }
                let cell_area = ((x1 - x0).abs() * (y1 - y0).abs()) / tbl_area;
                cells_meta.push(GridCellItem {
                    r0,
                    c0,
                    rowspan,
                    colspan,
                    text: txt,
                    area_ratio: cell_area,
                });
            }
        }

        // Open/incomplete corner-cell recovery: recover texts inside the table X[] x Y[] grid
        // whose surrounding border had a small drafting gap (so no closed cycle existed)
        if !unassigned_in_tbl.is_empty() {
            let mut open_slots: HashMap<(usize, usize), Vec<&TextItem>> = HashMap::new();
            for t in unassigned_in_tbl {
                let c_opt = (0..n_cols).find(|&c| t.cx >= x_edges[c] - pad && t.cx <= x_edges[c + 1] + pad);
                let r_opt = (0..n_rows).find(|&r| t.cy <= y_edges[r] + pad && t.cy >= y_edges[r + 1] - pad);
                if let (Some(r), Some(c)) = (r_opt, c_opt) {
                    if !covered[r][c] {
                        open_slots.entry((r, c)).or_default().push(t);
                    }
                }
            }
            for ((r, c), mut items) in open_slots {
                let txt = join_cell_texts_rs(&mut items);
                if !txt.is_empty() {
                    covered[r][c] = true;
                    grid[r][c] = txt.clone();
                    let cell_area =
                        ((x_edges[c + 1] - x_edges[c]).abs() * (y_edges[r] - y_edges[r + 1]).abs())
                            / tbl_area;
                    cells_meta.push(GridCellItem {
                        r0: r,
                        c0: c,
                        rowspan: 1,
                        colspan: 1,
                        text: txt,
                        area_ratio: cell_area,
                    });
                }
            }
        }
        cells_meta.sort_by_key(|c| (c.r0, c.c0));
        if cells_meta.len() < 2 {
            continue;
        }
        // Collapse completely empty ghost columns (e.g. stray hatch/tick vertical lines inside a table)
        let active_cols: Vec<usize> = (0..n_cols)
            .filter(|&c| grid.iter().any(|r| r.get(c).is_some_and(|s| !s.trim().is_empty())))
            .collect();
        let (n_cols, grid, cells_meta) = if !active_cols.is_empty() && active_cols.len() < n_cols {
            let mut old_to_new: Vec<Option<usize>> = vec![None; n_cols];
            for (new_c, &old_c) in active_cols.iter().enumerate() {
                old_to_new[old_c] = Some(new_c);
            }
            let new_grid: Vec<Vec<String>> = grid
                .into_iter()
                .map(|r| {
                    active_cols
                        .iter()
                        .map(|&c| r.get(c).cloned().unwrap_or_default())
                        .collect()
                })
                .collect();
            let mut new_cells: Vec<GridCellItem> = Vec::with_capacity(cells_meta.len());
            for mut cm in cells_meta {
                let c_end = (cm.c0 + cm.colspan).min(n_cols);
                let mapped: Vec<usize> = (cm.c0..c_end).filter_map(|oc| old_to_new[oc]).collect();
                if let (Some(&first_c), Some(&last_c)) = (mapped.first(), mapped.last()) {
                    cm.c0 = first_c;
                    cm.colspan = (last_c - first_c + 1).max(1);
                    new_cells.push(cm);
                }
            }
            (active_cols.len(), new_grid, new_cells)
        } else {
            (n_cols, grid, cells_meta)
        };
        let rows_str: Vec<String> = grid
            .iter()
            .map(|r| r.join("  |  ").trim_end_matches(|c| c == ' ' || c == '|').to_string())
            .filter(|s| !s.trim().is_empty())
            .collect();
        if rows_str.len() >= 2 {
            if tw > raw_sheet_w * 0.85 && th > raw_sheet_h * 0.85 {
                let grid_area = (tw * th).max(1e-9);
                let has_giant_empty_cell = comp.iter().enumerate().any(|(li, &ci)| {
                    let (x0, y0, x1, y1) = cell_boxes[ci];
                    let cell_area = (x1 - x0) * (y1 - y0);
                    cell_area > grid_area * 0.45 && cell_txts[li].len() <= 2
                });
                let fill_ratio = (cells_meta.len() as f64) / (comp.len().max(1) as f64);
                if has_giant_empty_cell || (fill_ratio < 0.20 && rows_str.len() <= 2) {
                    continue;
                }
            }
            let bbox_arr = [r2(tx0), r2(ty0), r2(tx1), r2(ty1)];
            let avg_rh = (ty1 - ty0) / (n_rows.max(1) as f64);
            let table_title = find_table_title_rs(texts, bbox_arr, avg_rh);
            tables_out.push(GridTableItem {
                source: "line_grid",
                table_title,
                bbox: bbox_arr,
                row_count: n_rows,
                col_count: n_cols,
                cell_count: cells_meta.len().max(comp.len()),
                rows: rows_str,
                grid,
                cells: cells_meta,
                handle: None,
                space: None,
                angle_deg: None,
            });
        }
    }
        tables_out
    }

    let mut tables_out = build_from_ortho(&ortho_segs, texts, native_tables, smart_bbox, med_th);

    // Orientation-invariant pass: recover line-grid tables drawn at arbitrary non-orthogonal angles (3 deg .. 87 deg)
    if oblique_segs.len() >= 6 {
        let mut bins: [Vec<usize>; 90] = std::array::from_fn(|_| Vec::new());
        let mut seg_angles: Vec<f64> = Vec::with_capacity(oblique_segs.len());
        for (i, &(a, b)) in oblique_segs.iter().enumerate() {
            let ang = (b.1 - a.1)
                .atan2(b.0 - a.0)
                .rem_euclid(std::f64::consts::FRAC_PI_2);
            seg_angles.push(ang);
            let deg = ((ang.to_degrees()).floor() as usize).min(89);
            if (3..=87).contains(&deg) {
                bins[deg].push(i);
            }
        }
        let mut peak_bins: Vec<(usize, usize)> = bins
            .iter()
            .enumerate()
            .filter(|(_, v)| v.len() >= 6)
            .map(|(d, v)| (d, v.len()))
            .collect();
        peak_bins.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let mut picked_angles: Vec<usize> = Vec::new();
        for (d, _) in peak_bins {
            if picked_angles
                .iter()
                .all(|&pd| (pd as isize - d as isize).abs() > 3)
            {
                picked_angles.push(d);
                if picked_angles.len() >= 4 {
                    break;
                }
            }
        }

        let iou_bboxes = |a: [f64; 4], b: [f64; 4]| -> f64 {
            let ix0 = a[0].max(b[0]);
            let iy0 = a[1].max(b[1]);
            let ix1 = a[2].min(b[2]);
            let iy1 = a[3].min(b[3]);
            if ix1 <= ix0 || iy1 <= iy0 {
                return 0.0;
            }
            let inter = (ix1 - ix0) * (iy1 - iy0);
            let uni = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0)
                + (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0)
                - inter;
            inter / uni.max(1e-6)
        };

        for bin_d in picked_angles {
            let target_rad = (bin_d as f64 + 0.5).to_radians();
            let tol_rad = 2.0_f64.to_radians();
            let mut sum_a = 0.0_f64;
            let mut cnt_a = 0usize;
            for &ang in &seg_angles {
                if (ang - target_rad).abs() <= tol_rad {
                    sum_a += ang;
                    cnt_a += 1;
                }
            }
            if cnt_a < 6 {
                continue;
            }
            let theta = sum_a / (cnt_a as f64);
            let (cn, sn) = ((-theta).cos(), (-theta).sin());
            let (cp, sp) = (theta.cos(), theta.sin());

            let mut rot_ortho: Vec<((f64, f64), (f64, f64), bool)> = Vec::new();
            for &(a, b) in &oblique_segs {
                let ra = rot_xy(a.0, a.1, cn, sn);
                let rb = rot_xy(b.0, b.1, cn, sn);
                let dx = (rb.0 - ra.0).abs();
                let dy = (rb.1 - ra.1).abs();
                let len = dx.hypot(dy);
                if len < min_seg_len {
                    continue;
                }
                if dy <= len * 0.015 && dx >= min_seg_len {
                    let y = 0.5 * (ra.1 + rb.1);
                    rot_ortho.push(((ra.0.min(rb.0), y), (ra.0.max(rb.0), y), true));
                } else if dx <= len * 0.015 && dy >= min_seg_len {
                    let x = 0.5 * (ra.0 + rb.0);
                    rot_ortho.push(((x, ra.1.min(rb.1)), (x, ra.1.max(rb.1)), false));
                }
            }
            if rot_ortho.len() < 6 {
                continue;
            }

            let rot_texts: Vec<TextItem> = texts
                .iter()
                .map(|t| {
                    let (rx, ry) = rot_xy(t.x, t.y, cn, sn);
                    let (rcx, rcy) = rot_xy(t.cx, t.cy, cn, sn);
                    let mut nt = t.clone();
                    nt.x = rx;
                    nt.y = ry;
                    nt.cx = rcx;
                    nt.cy = rcy;
                    nt
                })
                .collect();
            let rot_smart_bbox = smart_bbox.map(|bb| {
                let pts = [
                    rot_xy(bb.xmin, bb.ymin, cn, sn),
                    rot_xy(bb.xmax, bb.ymin, cn, sn),
                    rot_xy(bb.xmax, bb.ymax, cn, sn),
                    rot_xy(bb.xmin, bb.ymax, cn, sn),
                ];
                let x0 = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
                let y0 = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
                let x1 = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
                let y1 = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
                BBoxDict::from_bounds(x0, y0, x1, y1)
            });

            let rot_tables = build_from_ortho(
                &rot_ortho,
                &rot_texts,
                &[],
                rot_smart_bbox.as_ref(),
                med_th,
            );
            let r2 = |v: f64| (v * 100.0).round() / 100.0;
            let ang_deg = r2(theta.to_degrees());
            for mut gt in rot_tables {
                let corners = [
                    rot_xy(gt.bbox[0], gt.bbox[1], cp, sp),
                    rot_xy(gt.bbox[2], gt.bbox[1], cp, sp),
                    rot_xy(gt.bbox[2], gt.bbox[3], cp, sp),
                    rot_xy(gt.bbox[0], gt.bbox[3], cp, sp),
                ];
                let wx0 = r2(corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min));
                let wy0 = r2(corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min));
                let wx1 = r2(corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max));
                let wy1 = r2(corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max));
                gt.bbox = [wx0, wy0, wx1, wy1];
                gt.angle_deg = Some(ang_deg);

                let dup = native_tables.iter().any(|nt| iou_bboxes(gt.bbox, nt.bbox) > 0.45)
                    || tables_out.iter().any(|ex| iou_bboxes(gt.bbox, ex.bbox) > 0.45);
                if !dup {
                    tables_out.push(gt);
                }
            }
        }
    }

    tables_out.sort_by(|a, b| b.bbox[3].total_cmp(&a.bbox[3]).then_with(|| a.bbox[0].total_cmp(&b.bbox[0])));
    let total_tables = tables_out.len();
    let truncated = total_tables > 64;
    tables_out.truncate(64);
    (tables_out, total_tables, truncated, None)
}

/// Join multiple text entities inside a single grid cell in natural visual reading order:
/// groups same-line fragments within `0.78 * max(h1, h2)` sorted left-to-right, and
/// stitches raised superscript unit digits (`m` + `3` -> `m³`, `m` + `2` -> `m²`).
fn join_cell_texts_rs(items: &mut [&TextItem]) -> String {
    if items.len() <= 1 {
        return items.first().map(|t| t.text.clone()).unwrap_or_default();
    }
    let mut hs: Vec<f64> = items
        .iter()
        .map(|t| t.height.abs())
        .filter(|&h| h.is_finite() && h > 1e-6)
        .collect();
    hs.sort_by(f64::total_cmp);
    let med_h = hs.get(hs.len() / 2).copied().unwrap_or(1e-4).max(1e-4);
    items.sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));
    let mut lines: Vec<Vec<&TextItem>> = Vec::new();
    for &it in items.iter() {
        let mut placed = false;
        for line in &mut lines {
            let ref_y = line.iter().map(|t| t.y).sum::<f64>() / (line.len() as f64);
            let max_h = line
                .iter()
                .map(|t| t.height.abs())
                .fold(it.height.abs(), f64::max)
                .max(med_h);
            if (ref_y - it.y).abs() <= max_h * 0.78 {
                line.push(it);
                placed = true;
                break;
            }
        }
        if !placed {
            lines.push(vec![it]);
        }
    }
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
    for mut line in lines {
        line.sort_by(|a, b| a.x.total_cmp(&b.x));
        let mut s = String::new();
        for (i, &it) in line.iter().enumerate() {
            let t = it.text.trim();
            if t.is_empty() {
                continue;
            }
            if i > 0 && !s.is_empty() {
                let prev = line[i - 1];
                let prev_h = prev.height.abs().max(med_h);
                let cur_h = it.height.abs();
                let is_sup_digit = matches!(t, "2" | "3")
                    && (cur_h <= prev_h * 0.82 || it.y > prev.y + prev_h * 0.12)
                    && (it.x - prev.x) <= prev_h * 2.2
                    && (s.ends_with('m') || s.ends_with('M'));
                if is_sup_digit {
                    s.push(if t == "3" { '³' } else { '²' });
                    continue;
                }
                s.push(' ');
            }
            s.push_str(t);
        }
        if !s.is_empty() {
            out_lines.push(s);
        }
    }
    out_lines.join(" ")
}

/// Extract structured `title_block` from the bottom-right corner grid table or text cluster.
/// Supports multilingual Chinese GB/T and ISO/ASME/DIN engineering title-block labels.
fn extract_title_block_rs(
    texts: &[TextItem],
    grid_tables: &[GridTableItem],
    bbox: Option<&BBoxDict>,
) -> Option<TitleBlockInfo> {
    let bb = bbox?;
    let kw_list_zh = [
        "图号", "图 号", "图名", "比例", "比 例", "日期", "日 期", "设计", "设 计", "校核",
        "校 核", "审查", "审 查", "核定", "核 定", "制图", "制 图", "工程", "有限公司", "设计院",
    ];
    let kw_list_en = [
        "DWG NO",
        "DWG. NO",
        "DRAWING NO",
        "DOC NO",
        "DOCUMENT NO",
        "DRAWING TITLE",
        "TITLE",
        "PROJECT",
        "SCALE",
        "DATE",
        "REVISION",
        "REV",
        "DRAWN",
        "DESIGNED",
        "CHECKED",
        "APPROVED",
        "SHEET",
    ];
    let count_kw = |blob: &str| -> usize {
        let up = blob.to_ascii_uppercase();
        let zh = kw_list_zh.iter().filter(|&&k| blob.contains(k)).count();
        let en = kw_list_en.iter().filter(|&&k| up.contains(k)).count();
        zh + en
    };
    let clean_key = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_whitespace() && *c != ':' && *c != '：' && *c != '.')
            .collect()
    };
    let norm_en_key = |s: &str| -> String {
        s.trim()
            .trim_end_matches([':', '：'])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_uppercase()
    };

    // 1. Prefer a line_grid table in the bottom-right region containing title-block keywords
    let mut best_gt: Option<&GridTableItem> = None;
    let mut best_score = 0usize;
    for gt in grid_tables {
        let cx = 0.5 * (gt.bbox[0] + gt.bbox[2]);
        let cy = 0.5 * (gt.bbox[1] + gt.bbox[3]);
        let covers_most_of_bbox = (gt.bbox[2] - gt.bbox[0]) >= bb.width * 0.70
            && (gt.bbox[3] - gt.bbox[1]) >= bb.height * 0.70;
        if !covers_most_of_bbox && (cx < bb.xmin + bb.width * 0.45 || cy > bb.ymin + bb.height * 0.45) {
            continue;
        }
        let blob = gt.rows.join("\n");
        let sc = count_kw(&blob);
        if sc >= 2 && sc > best_score {
            best_score = sc;
            best_gt = Some(gt);
        }
    }

    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    let mut raw_cells: Vec<(String, String)> = Vec::new();
    let raw_rows: Vec<String>;
    let tb_bbox: [f64; 4];
    let mut source: &'static str = "grid_table";

    let key_labels_zh = [
        "核定", "审查", "校核", "设计", "制图", "比例", "日期", "图号", "图名", "阶段", "专业",
        "工程名称", "项目名称", "设计单位", "合同编号", "招标编号",
    ];
    let key_labels_en = [
        "DRAWING NO",
        "DWG NO",
        "DOC NO",
        "DOCUMENT NO",
        "DRAWING TITLE",
        "TITLE",
        "PROJECT",
        "SCALE",
        "DATE",
        "REVISION",
        "REV",
        "DRAWN BY",
        "DRAWN",
        "DESIGNED",
        "CHECKED",
        "APPROVED",
        "SHEET",
        "SIZE",
    ];
    let is_any_key_label = |raw: &str| -> bool {
        let ck = clean_key(raw);
        let en = norm_en_key(raw);
        let en_compact = en.replace('.', "");
        key_labels_zh.iter().any(|&kl| ck == kl || ck.starts_with(kl))
            || key_labels_en
                .iter()
                .any(|&kl| en_compact == kl || en_compact.starts_with(&format!("{kl} ")))
    };

    let mut tb_grid: Vec<Vec<String>> = Vec::new();
    if let Some(gt) = best_gt {
        tb_bbox = gt.bbox;
        raw_rows = gt.rows.clone();
        tb_grid = gt.grid.clone();
        for r_idx in 0..gt.grid.len() {
            let row = &gt.grid[r_idx];
            let mut c = 0usize;
            while c < row.len() {
                let cell_txt = row[c].trim();
                if cell_txt.is_empty() {
                    c += 1;
                    continue;
                }
                // Check inline "KEY: VALUE" or "KEY：VALUE"
                if let Some((k_part, v_part)) = cell_txt.split_once([':', '：']) {
                    let kp = k_part.trim();
                    let vp = v_part.trim();
                    if !kp.is_empty() && !vp.is_empty() {
                        raw_cells.push((kp.to_string(), vp.to_string()));
                    }
                }
                let ck = clean_key(cell_txt);
                let en = norm_en_key(cell_txt).replace('.', "");
                let mut matched_key: Option<&str> = None;
                let mut is_date_key = false;
                for &kl in &key_labels_zh {
                    if ck == kl {
                        matched_key = Some(kl);
                        is_date_key = kl == "日期";
                        break;
                    } else if let Some(rest) = ck.strip_prefix(kl) {
                        if !rest.is_empty() && (kl != "日期" || is_valid_date_field(rest)) {
                            fields.entry(kl.to_string()).or_insert_with(|| rest.to_string());
                            raw_cells.push((kl.to_string(), rest.to_string()));
                        }
                    }
                }
                if matched_key.is_none() {
                    for &kl in &key_labels_en {
                        if en == kl {
                            matched_key = Some(kl);
                            is_date_key = kl == "DATE";
                            break;
                        } else if let Some(rest) = en.strip_prefix(kl) {
                            let rest_trim = rest.trim_start_matches(|ch: char| ch.is_whitespace() || ch == ':' || ch == '.');
                            if !rest_trim.is_empty()
                                && rest.starts_with(|ch: char| ch.is_whitespace() || ch == ':')
                                && (kl != "DATE" || is_valid_date_field(rest_trim))
                            {
                                let orig_val = cell_txt
                                    .get(cell_txt.len().saturating_sub(rest_trim.len())..)
                                    .unwrap_or(rest_trim)
                                    .trim();
                                fields.entry(kl.to_string()).or_insert_with(|| orig_val.to_string());
                                raw_cells.push((kl.to_string(), orig_val.to_string()));
                            }
                        }
                    }
                }
                if let Some(kl) = matched_key {
                    let mut filled_left = false;
                    for nc in (c + 1)..row.len() {
                        let v = row[nc].trim();
                        if v.is_empty() {
                            continue;
                        }
                        if is_any_key_label(v) {
                            break;
                        }
                        if is_date_key && !is_valid_date_field(v) {
                            break;
                        }
                        fields.entry(kl.to_string()).or_insert_with(|| v.to_string());
                        raw_cells.push((kl.to_string(), v.to_string()));
                        filled_left = true;
                        break;
                    }
                    // Also check vertical top-label neighbor (r_idx, c) -> (r_idx + 1, c)
                    if !filled_left && r_idx + 1 < gt.grid.len() && c < gt.grid[r_idx + 1].len() {
                        let below = gt.grid[r_idx + 1][c].trim();
                        if !below.is_empty()
                            && !is_any_key_label(below)
                            && (!is_date_key || is_valid_date_field(below))
                        {
                            fields.entry(kl.to_string()).or_insert_with(|| below.to_string());
                            raw_cells.push((kl.to_string(), below.to_string()));
                        }
                    }
                }
                c += 1;
            }
        }
    } else {
        // Fallback: bottom-right text cluster (also handles sparse sheets where smart_bbox clipped to the title block itself)
        let rx0 = bb.xmin + bb.width * 0.58;
        let ry1 = bb.ymin + bb.height * 0.30;
        let mut br_texts: Vec<&TextItem> = texts
            .iter()
            .filter(|t| t.x >= rx0 && t.y <= ry1 && t.etype != "ACAD_TABLE_CELL")
            .collect();
        if br_texts.len() < 4 && texts.len() <= 40 {
            let pad = (bb.width.max(bb.height) * 0.002).max(1e-4);
            let in_bb: Vec<&TextItem> = texts
                .iter()
                .filter(|t| {
                    t.x >= bb.xmin - pad
                        && t.x <= bb.xmax + pad
                        && t.y >= bb.ymin - pad
                        && t.y <= bb.ymax + pad
                        && t.etype != "ACAD_TABLE_CELL"
                })
                .collect();
            if in_bb.len() >= 4 {
                br_texts = in_bb;
            }
        }
        if br_texts.len() < 4 {
            return None;
        }
        let blob: String = br_texts.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" ");
        if count_kw(&blob) < 3 {
            return None;
        }
        source = "bottom_right_cluster";
        let mut bx0 = f64::INFINITY;
        let mut by0 = f64::INFINITY;
        let mut bx1 = f64::NEG_INFINITY;
        let mut by1 = f64::NEG_INFINITY;
        for t in &br_texts {
            bx0 = bx0.min(t.x);
            by0 = by0.min(t.y);
            bx1 = bx1.max(t.x);
            by1 = by1.max(t.y);
        }
        let r2 = |v: f64| (v * 100.0).round() / 100.0;
        tb_bbox = [r2(bx0), r2(by0), r2(bx1), r2(by1)];
        let br_owned: Vec<TextItem> = br_texts.into_iter().cloned().collect();
        raw_rows = build_text_rows_rs(&br_owned).into_iter().map(|r| r.line).collect();
        for row_s in &raw_rows {
            let parts: Vec<&str> = row_s.split("  |  ").map(str::trim).filter(|s| !s.is_empty()).collect();
            for (idx, &cell_txt) in parts.iter().enumerate() {
                if let Some((kp, vp)) = cell_txt.split_once([':', '：']) {
                    let kp = kp.trim();
                    let vp = vp.trim();
                    if !kp.is_empty() && !vp.is_empty() {
                        raw_cells.push((kp.to_string(), vp.to_string()));
                        let en = norm_en_key(kp).replace('.', "");
                        let ck = clean_key(kp);
                        for &kl in &key_labels_zh {
                            if ck == kl {
                                fields.entry(kl.to_string()).or_insert_with(|| vp.to_string());
                            }
                        }
                        for &kl in &key_labels_en {
                            if en == kl {
                                fields.entry(kl.to_string()).or_insert_with(|| vp.to_string());
                            }
                        }
                    }
                } else if idx + 1 < parts.len() {
                    let ck = clean_key(cell_txt);
                    let en = norm_en_key(cell_txt).replace('.', "");
                    let nxt = parts[idx + 1];
                    if !is_any_key_label(nxt) {
                        for &kl in &key_labels_zh {
                            if ck == kl && (kl != "日期" || is_valid_date_field(nxt)) {
                                fields.entry(kl.to_string()).or_insert_with(|| nxt.to_string());
                                raw_cells.push((kl.to_string(), nxt.to_string()));
                            }
                        }
                        for &kl in &key_labels_en {
                            if en == kl && (kl != "DATE" || is_valid_date_field(nxt)) {
                                fields.entry(kl.to_string()).or_insert_with(|| nxt.to_string());
                                raw_cells.push((kl.to_string(), nxt.to_string()));
                            }
                        }
                    }
                }
            }
        }
    }

    let first_field = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|k| fields.get(*k).cloned())
    };
    if tb_grid.is_empty() {
        tb_grid = raw_rows
            .iter()
            .map(|r| {
                r.split("  |  ")
                    .map(|c| c.trim().to_string())
                    .filter(|c| !c.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|r| !r.is_empty())
            .collect();
    }

    // Deterministic label-neighbor contract only (zero domain keyword/length heuristics):
    // When no explicit label cell matches, fields faithfully return None while full `grid` &
    // `title_block_raw_cells` are exposed for upstream LLM/VLM interpretation.
    let company = first_field(&["设计单位", "COMPANY", "CLIENT"]);
    let project = first_field(&["工程名称", "项目名称", "PROJECT", "工程"]);
    let is_title_boilerplate = |s: &str| -> bool {
        let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        let inner = compact.trim_matches(&['(', ')', '（', '）', '[', ']', '【', '】'][..]);
        let cu = inner.to_ascii_uppercase();
        (inner.contains('共') && inner.contains('张'))
            || (inner.contains('第') && inner.contains('张'))
            || (inner.contains('共') && inner.contains('页'))
            || (inner.contains('第') && inner.contains('页'))
            || (cu.contains("SHEET") && cu.contains("OF"))
            || (cu.contains("PAGE") && cu.contains("OF"))
    };
/// Structural title-candidate scorer (core kernel, zero drawing-title lexicon).
/// Ranks title-block cells strictly via orientation-agnostic prominence: CAD text height rank,
/// physical cell area share (`area_ratio`), merge span (`rowspan * colspan`), and structural
/// label-neighbor checks — with ZERO hardcoded vertical row-index (`r == 0` / `r >= 2`) biases,
/// so both vertical stacked and horizontal ISO/AIA title blocks work identically.
/// Consults `domains::titleblock` strictly as a read-only exclusion filter when enabled.
fn score_title_block_candidate(
    tb_grid: &[Vec<String>],
    gt_opt: Option<&GridTableItem>,
    tb_bbox: [f64; 4],
    texts: &[TextItem],
    captured_non_title_vals: &HashSet<String>,
    use_domain_exclusions: bool,
) -> Option<TitleCandidate> {
    if tb_grid.is_empty() {
        return None;
    }
    let pad = ((tb_bbox[2] - tb_bbox[0]).max(tb_bbox[3] - tb_bbox[1]) * 0.05).max(1e-6);
    let tb_texts: Vec<&TextItem> = texts
        .iter()
        .filter(|t| {
            t.cx >= tb_bbox[0] - pad
                && t.cx <= tb_bbox[2] + pad
                && t.cy >= tb_bbox[1] - pad
                && t.cy <= tb_bbox[3] + pad
                && t.height.is_finite()
                && t.height.abs() > 1e-6
        })
        .collect();
    let mut all_hs: Vec<f64> = tb_texts.iter().map(|t| t.height.abs()).collect();
    all_hs.sort_by(|a, b| a.total_cmp(b));
    let med_tb_h = all_hs.get(all_hs.len() / 2).copied().unwrap_or(0.0);
    let mut distinct_hs: Vec<f64> = all_hs;
    distinct_hs.reverse();
    distinct_hs.dedup_by(|a, b| (*a - *b).abs() <= (*a).max(*b) * 0.08);
    let h_top1 = distinct_hs.first().copied().unwrap_or(0.0);
    let h_top2 = distinct_hs.get(1).copied().unwrap_or(h_top1);

    let lookup_cell_height = |cell_txt: &str| -> f64 {
        let mut best_h = 0.0_f64;
        for line in cell_txt.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let line_compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
            if line_compact.is_empty() {
                continue;
            }
            for t in &tb_texts {
                let tc: String = t.text.chars().filter(|c| !c.is_whitespace()).collect();
                if tc.is_empty() {
                    continue;
                }
                if tc == line_compact || line_compact.contains(&tc) || tc.contains(&line_compact) {
                    best_h = best_h.max(t.height.abs());
                }
            }
        }
        best_h
    };

    // Build deduplicated cell list with (r, c, rowspan, colspan, area_ratio, text)
    let mut cells: Vec<(usize, usize, usize, usize, f64, String)> = Vec::new();
    if let Some(gt) = gt_opt {
        if !gt.cells.is_empty() {
            for cell in &gt.cells {
                let txt = cell.text.trim();
                if !txt.is_empty() {
                    cells.push((
                        cell.r0,
                        cell.c0,
                        cell.rowspan.max(1),
                        cell.colspan.max(1),
                        cell.area_ratio,
                        txt.to_string(),
                    ));
                }
            }
        }
    }
    if cells.is_empty() {
        let mut seen_text: HashSet<String> = HashSet::new();
        for (r, row) in tb_grid.iter().enumerate() {
            for (c, txt) in row.iter().enumerate() {
                let t = txt.trim();
                if !t.is_empty() && seen_text.insert(t.to_string()) {
                    cells.push((r, c, 1, 1, 0.0, t.to_string()));
                }
            }
        }
    }
    if cells.is_empty() {
        return None;
    }

    let n_rows = tb_grid.len();
    let n_cols = tb_grid.iter().map(|r| r.len()).max().unwrap_or(0);
    let has_2d_merged_box = cells.iter().any(|(_, _, rs, cs, _, _)| *rs >= 2 && *cs >= 2);
    let max_span = cells
        .iter()
        .map(|(_, _, rs, cs, _, _)| rs * cs)
        .max()
        .unwrap_or(1);
    let max_area_ratio = cells
        .iter()
        .map(|(_, _, _, _, ar, _)| *ar)
        .fold(0.0_f64, f64::max);

    let is_code_or_numeric = |s: &str| -> bool {
        let non_ws: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
        if non_ws.len() < 3 {
            return true;
        }
        let digit_punct = non_ws
            .iter()
            .filter(|c| {
                c.is_ascii_digit()
                    || matches!(c, '.' | '-' | '/' | ':' | '_' | '#' | '(' | ')' | '（' | '）')
            })
            .count();
        if digit_punct * 2 >= non_ws.len() {
            return true;
        }
        // Short ASCII code token (e.g., "A1", "S1-04", "A-101", "GB/T", "DWG1"):
        // reject ONLY when it contains an ASCII digit or code separator, NEVER pure alphabetic
        // short English titles like "ROOF", "SITE", "INDEX", "PLAN".
        let non_ascii = non_ws.iter().filter(|c| !c.is_ascii()).count();
        if non_ascii == 0 && non_ws.len() <= 6 {
            let has_code_marker = non_ws
                .iter()
                .any(|c| c.is_ascii_digit() || matches!(c, '-' | '/' | '_' | '.' | '#'));
            if has_code_marker {
                return true;
            }
        }
        false
    };

    let left_neighbor_text = |r: usize, c: usize| -> Option<&str> {
        if c == 0 || r >= tb_grid.len() {
            return None;
        }
        for pc in (0..c).rev() {
            if let Some(s) = tb_grid[r].get(pc) {
                let st = s.trim();
                if !st.is_empty() {
                    return Some(st);
                }
            }
        }
        None
    };

    let mut best: Option<(TitleCandidate, f64, f64)> = None;
    for (r, c, rs, cs, area_ratio, txt) in cells {
        let trimmed = txt.trim();
        // Trailing-colon cell (e.g. "Company (Logo):", "Drawing Title:", "设计单位：") is
        // structurally an unfilled field label, never a drawing title value.
        if trimmed.ends_with(':') || trimmed.ends_with('：') {
            continue;
        }
        let compact: String = trimmed.chars().filter(|ch| !ch.is_whitespace()).collect();
        if compact.chars().count() < 3 {
            continue;
        }
        if captured_non_title_vals.contains(&compact) {
            continue;
        }
        if is_code_or_numeric(trimmed) {
            continue;
        }
        if use_domain_exclusions
            && (domains::titleblock::is_titleblock_label(trimmed)
                || domains::titleblock::is_titleblock_boilerplate(trimmed))
        {
            continue;
        }

        let left = left_neighbor_text(r, c);
        if let Some(ltxt) = left {
            if use_domain_exclusions
                && domains::titleblock::is_titleblock_label(ltxt)
                && !domains::titleblock::is_explicit_title_label(ltxt)
            {
                continue;
            }
        }

        let mut score = 0.0_f64;
        let mut reasons: Vec<String> = Vec::new();

        // 1. CAD text height rank (orientation- and row-index-agnostic!)
        let ch = lookup_cell_height(trimmed);
        if h_top1 > 1e-6 && ch >= h_top1 * 0.95 {
            score += 3.5;
            reasons.push("top1_text_height".to_string());
        } else if h_top2 > 1e-6 && ch >= h_top2 * 0.92 && ch >= med_tb_h * 0.95 {
            score += 2.8;
            reasons.push("top2_text_height".to_string());
        } else if med_tb_h > 1e-6 && ch > 1e-6 && ch < med_tb_h * 0.85 {
            score -= 1.0;
            reasons.push("penalize_fine_print".to_string());
        }

        // 2. Physical cell area share (works equally well on horizontal ISO/AIA & vertical grids)
        if max_area_ratio > 1e-6 && area_ratio > 1e-6 {
            let rel_area = area_ratio / max_area_ratio;
            if rel_area >= 0.85 {
                score += 2.8;
                reasons.push("largest_cell_area".to_string());
            } else if rel_area >= 0.55 {
                score += 1.6;
                reasons.push("large_cell_area".to_string());
            }
        }

        // 3. Merged cell span bonus & 1D full-width header/footer strip vs 2D title box distinction
        //    (purely geometric aspect/merge topology, zero row-index bias)
        let span = rs * cs;
        if span >= 2 && span == max_span {
            score += 2.2;
            reasons.push(format!("largest_cell_span({rs}x{cs})"));
        } else if span >= 2 {
            score += 1.0 + 0.8 * (span as f64 / max_span.max(1) as f64);
            reasons.push(format!("merged_cell_span({rs}x{cs})"));
        }
        if n_rows >= 4 && n_cols >= 4 && has_2d_merged_box && rs == 1 && cs == n_cols {
            score -= 2.2;
            reasons.push("penalize_thin_fullwidth_strip".to_string());
        }

        // 4. Concise title length range (permits short EN titles like "ROOF"/"SITE"/"INDEX")
        let char_len = compact.chars().count();
        if (4..=60).contains(&char_len) {
            score += 1.2;
            reasons.push("title_length_range".to_string());
        } else if char_len > 60 {
            score -= 1.0;
        }

        if trimmed.contains('\n') || (char_len >= 8 && !trimmed.contains(':') && !trimmed.contains('：')) {
            score += 0.8;
            reasons.push("descriptive_text".to_string());
        }

        if trimmed.contains(':') || trimmed.contains('：') {
            score -= 2.5;
            reasons.push("penalize_key_value_cell".to_string());
        }

        // 5. Structural left-neighbor label check (active even when domain exclusions are disabled)
        if let Some(ltxt) = left {
            let lcomp_len = ltxt.chars().filter(|ch| !ch.is_whitespace()).count();
            if c == 1 && lcomp_len <= 4 && tb_grid[r].iter().filter(|s| !s.trim().is_empty()).count() >= 3 {
                score -= 2.5;
                reasons.push("penalize_left_kv_slot".to_string());
            }
        }

        // Clean whitespace inside candidate text while preserving meaningful spaces
        let normalized_text = trimmed
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");

        let r2_score = (score * 100.0).round() / 100.0;
        if r2_score >= 2.0 {
            let replace = match &best {
                None => true,
                Some((prev, prev_h, prev_ar)) => {
                    if (r2_score - prev.score).abs() > 1e-6 {
                        r2_score > prev.score
                    } else if (ch - *prev_h).abs() > 1e-3 {
                        ch > *prev_h
                    } else if (area_ratio - *prev_ar).abs() > 1e-4 {
                        area_ratio > *prev_ar
                    } else {
                        normalized_text.chars().count() > prev.text.chars().count()
                    }
                }
            };
            if replace {
                best = Some((
                    TitleCandidate {
                        text: normalized_text,
                        cell: [r, c],
                        score: r2_score,
                        reasons,
                    },
                    ch,
                    area_ratio,
                ));
            }
        }
    }
    best.map(|(cand, _, _)| cand)
}

    let mut fields_rejected: Vec<RejectedTitleField> = Vec::new();
    let drawing_title = match first_field(&["图名", "DRAWING TITLE", "TITLE"]) {
        Some(v) if is_title_boilerplate(&v) => {
            rule_telemetry::record_hit("titleblock.reject_title_boilerplate");
            fields_rejected.push(RejectedTitleField {
                field: "drawing_title".to_string(),
                value: v,
                reason: "sheet_count_boilerplate",
            });
            None
        }
        other => other,
    };
    let drawing_no = match first_field(&["图号", "DRAWING NO", "DWG NO", "DOC NO", "DOCUMENT NO"]) {
        Some(v) => {
            if let Some(reason) = validate_title_drawing_no(&v, is_strict_calendar_date, is_title_boilerplate) {
                rule_telemetry::record_hit("titleblock.reject_drawing_no");
                fields_rejected.push(RejectedTitleField {
                    field: "drawing_no".to_string(),
                    value: v,
                    reason,
                });
                None
            } else {
                Some(v)
            }
        }
        None => None,
    };
    let scale = match first_field(&["比例", "SCALE"]) {
        Some(v) => {
            if let Some(reason) = validate_title_scale(&v) {
                rule_telemetry::record_hit("titleblock.reject_scale");
                fields_rejected.push(RejectedTitleField {
                    field: "scale".to_string(),
                    value: v,
                    reason,
                });
                None
            } else {
                Some(v)
            }
        }
        None => None,
    };
    let date = match first_field(&["日期", "DATE"]) {
        Some(v) => {
            if !is_valid_date_field(&v) {
                rule_telemetry::record_hit("titleblock.reject_date");
                fields_rejected.push(RejectedTitleField {
                    field: "date".to_string(),
                    value: v,
                    reason: "invalid_date_format",
                });
                None
            } else {
                Some(v)
            }
        }
        None => None,
    };

    let mut captured_non_title: HashSet<String> = HashSet::new();
    for (k, v) in &fields {
        if !matches!(k.as_str(), "图名" | "DRAWING TITLE" | "TITLE") {
            let comp: String = v.chars().filter(|c| !c.is_whitespace()).collect();
            if !comp.is_empty() {
                captured_non_title.insert(comp);
            }
        }
    }
    let use_domain_exclusions =
        std::env::var("MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN").ok().as_deref() != Some("1");
    let drawing_title_candidate = score_title_block_candidate(
        &tb_grid,
        best_gt,
        tb_bbox,
        texts,
        &captured_non_title,
        use_domain_exclusions,
    );

    Some(TitleBlockInfo {
        source,
        bbox: tb_bbox,
        company,
        project,
        drawing_title,
        drawing_title_candidate,
        drawing_no,
        scale,
        date,
        fields,
        fields_rejected,
        raw_rows,
        title_block_raw_cells: raw_cells,
        grid: tb_grid,
    })
}

/// Extract language-agnostic paragraph text blocks via pure layout & geometry:
/// 1) Standalone multi-line `MTEXT` blocks with >= 24 non-whitespace chars;
/// 2) >= 3 consecutive left-aligned vertical lines (X deviation <= 1.5 * med_h,
///    uniform line spacing within 0.8 * med_h .. 3.0 * med_h),
/// strictly excluding texts inside `grid_tables`, `native_tables`, `ole_tables`, or `title_block`.
pub(crate) fn extract_design_notes_rs(
    texts: &[TextItem],
    grid_tables: &[GridTableItem],
    native_tables: &[NativeTableItem],
    ole_tables: &[advanced_tables::OleTableItem],
    title_block: Option<&TitleBlockInfo>,
) -> Vec<DesignNoteBlock> {
    let mut hs: Vec<f64> = texts
        .iter()
        .map(|t| t.height.abs())
        .filter(|&h| h.is_finite() && h > 1e-6)
        .collect();
    hs.sort_by(|a, b| a.total_cmp(b));
    let med_th = hs.get(hs.len() / 2).copied().unwrap_or(2.5);
    let table_pad = (med_th * 0.4).max(1e-4);
    let in_box = |x: f64, y: f64, b: [f64; 4], pad: f64| -> bool {
        x >= b[0] - pad && x <= b[2] + pad && y >= b[1] - pad && y <= b[3] + pad
    };
    let in_any_table = |x: f64, y: f64| -> bool {
        grid_tables.iter().any(|g| in_box(x, y, g.bbox, table_pad))
            || native_tables.iter().any(|n| in_box(x, y, n.bbox, table_pad))
            || ole_tables.iter().any(|o| in_box(x, y, o.bbox, table_pad))
            || title_block
                .map(|tb| in_box(x, y, tb.bbox, table_pad))
                .unwrap_or(false)
    };

    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let mut out: Vec<DesignNoteBlock> = Vec::new();
    let mut used: Vec<bool> = vec![false; texts.len()];

    // Rule 1: Standalone MTEXT paragraphs (>= 24 non-whitespace chars) outside tables/title_block
    for (idx, item) in texts.iter().enumerate() {
        if used[idx] || item.etype == "ACAD_TABLE_CELL" || item.etype == "ACAD_TABLE_FIELD" {
            continue;
        }
        if in_any_table(item.x, item.y) || item.etype != "MTEXT" {
            continue;
        }
        let trimmed = item.text.trim();
        let non_ws_chars = trimmed.chars().filter(|c| !c.is_whitespace()).count();
        if non_ws_chars < 24 {
            continue;
        }
        used[idx] = true;
        let mut lines: Vec<String> = trimmed
            .split('\n')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if lines.len() == 1 {
            let body = &lines[0];
            let mut split_lines = Vec::new();
            let mut cur = String::new();
            let chars: Vec<char> = body.chars().collect();
            for ci in 0..chars.len() {
                if ci > 2
                    && chars[ci - 1].is_whitespace()
                    && chars[ci].is_ascii_digit()
                    && ci + 1 < chars.len()
                    && (chars[ci + 1] == '、' || chars[ci + 1] == '.' || chars[ci + 1] == '）')
                {
                    if !cur.trim().is_empty() {
                        split_lines.push(cur.trim().to_string());
                        cur.clear();
                    }
                }
                cur.push(chars[ci]);
            }
            if !cur.trim().is_empty() {
                split_lines.push(cur.trim().to_string());
            }
            if split_lines.len() > 1 {
                lines = split_lines;
            }
        }
        let text_joined = lines.join("\n");
        let hdr_title = lines.first().cloned().unwrap_or_default();
        out.push(DesignNoteBlock {
            header: hdr_title,
            bbox: [r2(item.x), r2(item.y), r2(item.x), r2(item.y)],
            line_count: lines.len(),
            lines,
            text: text_joined,
            space: None,
        });
    }

    // Rule 2: >= 3 consecutive left-aligned vertical lines with uniform spacing
    #[derive(Clone)]
    struct LineRow {
        x: f64,
        y: f64,
        x_end: f64,
        h: f64,
        text: String,
    }

    let mut remaining: Vec<(usize, &TextItem)> = texts
        .iter()
        .enumerate()
        .filter(|&(idx, t)| {
            !used[idx]
                && t.etype != "ACAD_TABLE_CELL"
                && t.etype != "ACAD_TABLE_FIELD"
                && !in_any_table(t.x, t.y)
                && !t.text.trim().is_empty()
        })
        .collect();
    remaining.sort_by(|a, b| b.1.y.total_cmp(&a.1.y).then_with(|| a.1.x.total_cmp(&b.1.x)));

    // Merge short horizontal continuations on the same baseline (e.g. "1." + body text)
    let mut rows: Vec<LineRow> = Vec::new();
    for (_idx, t) in remaining {
        let th = if t.height.is_finite() && t.height.abs() > 1e-6 {
            t.height.abs()
        } else {
            med_th
        };
        let txt = t.text.trim();
        let est_w = (txt.chars().count() as f64) * th * 0.7;
        if let Some(last) = rows.iter_mut().rev().find(|r| {
            let ref_h = r.h.max(th).max(med_th);
            (r.y - t.y).abs() <= ref_h * 0.45
                && t.x >= r.x
                && (t.x - r.x_end) <= ref_h * 6.0
        }) {
            if !last.text.is_empty() {
                last.text.push(' ');
            }
            last.text.push_str(txt);
            last.x_end = last.x_end.max(t.x + est_w);
        } else {
            rows.push(LineRow {
                x: t.x,
                y: t.y,
                x_end: t.x + est_w,
                h: th,
                text: txt.to_string(),
            });
        }
    }

    let mut row_used = vec![false; rows.len()];
    for i in 0..rows.len() {
        if row_used[i] {
            continue;
        }
        let anchor_x = rows[i].x;
        let x_tol = (med_th * 1.5).max(1e-4);
        let step_min = (med_th * 0.8).max(1e-4);
        let step_max = (med_th * 3.0).max(1e-3);

        let mut cluster_indices = vec![i];
        let mut prev_y = rows[i].y;
        let mut prev_dy: Option<f64> = None;

        for (j, rj) in rows.iter().enumerate().skip(i + 1) {
            if row_used[j] {
                continue;
            }
            let dy = prev_y - rj.y;
            if dy > step_max {
                break;
            }
            if dy < step_min {
                continue;
            }
            if (rj.x - anchor_x).abs() > x_tol {
                continue;
            }
            if let Some(pdy) = prev_dy {
                if dy > pdy * 1.85 || dy < pdy * 0.55 {
                    continue;
                }
            } else {
                prev_dy = Some(dy);
            }
            cluster_indices.push(j);
            prev_y = rj.y;
        }

        if cluster_indices.len() < 3 {
            continue;
        }
        let non_ws_total: usize = cluster_indices
            .iter()
            .map(|&k| rows[k].text.chars().filter(|c| !c.is_whitespace()).count())
            .sum();
        if non_ws_total < 12 {
            continue;
        }

        let mut lines = Vec::with_capacity(cluster_indices.len());
        let mut bx0 = f64::INFINITY;
        let mut by0 = f64::INFINITY;
        let mut bx1 = f64::NEG_INFINITY;
        let mut by1 = f64::NEG_INFINITY;
        for &k in &cluster_indices {
            row_used[k] = true;
            let r = &rows[k];
            bx0 = bx0.min(r.x);
            by0 = by0.min(r.y);
            bx1 = bx1.max(r.x);
            by1 = by1.max(r.y);
            lines.push(r.text.clone());
        }
        let text_joined = lines.join("\n");
        let hdr_title = lines.first().cloned().unwrap_or_default();
        out.push(DesignNoteBlock {
            header: hdr_title,
            bbox: [r2(bx0), r2(by0), r2(bx1), r2(by1)],
            line_count: lines.len(),
            lines,
            text: text_joined,
            space: None,
        });
    }
    out
}

pub(crate) fn parse_explicit_unit_to_meters(unit: Option<&str>) -> Result<Option<f64>, String> {
    let Some(raw) = unit else {
        return Ok(None);
    };
    let u = raw.trim().to_ascii_lowercase();
    match u.as_str() {
        "" | "auto" => Ok(None),
        "mm" | "millimeter" | "millimeters" => Ok(Some(0.001)),
        "cm" | "centimeter" | "centimeters" => Ok(Some(0.01)),
        "m" | "meter" | "meters" => Ok(Some(1.0)),
        "in" | "inch" | "inches" => Ok(Some(0.0254)),
        "ft" | "foot" | "feet" => Ok(Some(0.3048)),
        _ => Err(format!(
            "InvalidUnit: unsupported --unit '{}', expected auto|mm|cm|m|in|ft",
            raw
        )),
    }
}

pub fn stats_impl(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    layer_filter: Option<&str>,
    region_bbox: Option<(f64, f64, f64, f64)>,
) -> Result<StatsOutput, String> {
    stats_impl_with_measure_opts(path_str, layout_arg, auto_rotate, layer_filter, region_bbox, None, None)
}

pub fn stats_impl_with_measure_opts(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    layer_filter: Option<&str>,
    region_bbox: Option<(f64, f64, f64, f64)>,
    unit_arg: Option<&str>,
    scale_arg: Option<f64>,
) -> Result<StatsOutput, String> {
    let explicit_to_m = parse_explicit_unit_to_meters(unit_arg)?;
    let s_mult = match scale_arg {
        Some(s) if s.is_finite() && s > 0.0 => s,
        Some(s) => return Err(format!("InvalidScale: --scale must be finite and > 0 (got {s})")),
        None => 1.0,
    };
    let cached = load_cad_doc_cached(path_str)?;
    let probe = cached.probe.clone();
    let unit_mismatch_warning = {
        let doc = &cached.doc;
        let layer_states = build_layer_states(doc);
        let (_raw_layout, _br_h, ents, _layouts) = resolve_active_layout(doc, layout_arg, &layer_states)?;
        detect_unit_mismatch_for_doc(doc, &ents)
    };
    drop(cached);

    let scene = crate::scene_ir::load_or_build_scene_with_rotate(path_str, layout_arg, auto_rotate)?;
    let layers_vec: Vec<String> = layer_filter
        .map(|lf| {
            lf.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let layer_set: HashSet<String> = layers_vec.iter().map(|s| s.to_ascii_lowercase()).collect();
    let norm_region = region_bbox.map(|(x0, y0, x1, y1)| [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]);

    let loop_summary = crate::scene_ir::compute_closed_loops_with_gap_tol(
        &scene,
        &layers_vec,
        norm_region,
        None,
    );

    struct BlkAcc {
        count: usize,
        layers: HashSet<String>,
        dynamic_count: usize,
        sample_attribs: Vec<BTreeMap<String, String>>,
    }
    struct LyAcc {
        entity_count: usize,
        total_length: f64,
        closed_area: f64,
        types: BTreeMap<String, usize>,
    }

    let mut blk_map: HashMap<String, BlkAcc> = HashMap::new();
    let mut ly_map: HashMap<String, LyAcc> = HashMap::new();
    let mut vis_entities = 0usize;
    let mut total_inserts = 0usize;
    let mut total_length = 0.0_f64;
    let mut skipped_nonfinite_len = 0usize;

    let intersects_nb = |bb: [f64; 4]| -> bool {
        if let Some(nb) = norm_region {
            bb[2] >= nb[0] && bb[0] <= nb[2] && bb[3] >= nb[1] && bb[1] <= nb[3]
        } else {
            true
        }
    };

    for ent in &scene.entities {
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            continue;
        }
        if !intersects_nb(ent.bbox) {
            continue;
        }
        vis_entities += 1;
        let raw_len = if !matches!(
            ent.etype.as_str(),
            "DIMENSION"
                | "LEADER"
                | "MLEADER"
                | "ACAD_TABLE"
                | "HATCH"
                | "SOLID"
                | "3DFACE"
                | "WIPEOUT"
                | "RAY"
                | "XLINE"
                | "TEXT"
                | "MTEXT"
                | "ATTRIB"
                | "ATTDEF"
                | "POINT"
                | "STITCHED_TOKEN"
        ) {
            ent.length
        } else {
            0.0
        };
        let elen = if raw_len.is_finite() && raw_len >= 0.0 && raw_len <= MAX_SAFE_COORD * 4.0 {
            raw_len
        } else {
            skipped_nonfinite_len += 1;
            0.0
        };
        total_length += elen;
        let lacc = ly_map.entry(ent.layer.clone()).or_insert_with(|| LyAcc {
            entity_count: 0,
            total_length: 0.0,
            closed_area: 0.0,
            types: BTreeMap::new(),
        });
        lacc.entity_count += 1;
        lacc.total_length += elen;
        *lacc.types.entry(ent.etype.clone()).or_insert(0) += 1;
    }

    for lacc in ly_map.values_mut() {
        let _ = lacc;
    }
    for (ly_name, acc) in &mut ly_map {
        if let Some(&net) = loop_summary.by_layer_net_area.get(&ly_name.to_ascii_lowercase()) {
            acc.closed_area = net;
        }
    }

    for bi in &scene.block_instances {
        if !layer_set.is_empty() && !layer_set.contains(&bi.layer.to_ascii_lowercase()) {
            continue;
        }
        if !intersects_nb(bi.bbox) {
            continue;
        }
        total_inserts += 1;
        let is_dyn = bi.is_dynamic_block
            || bi.block_name.starts_with("*U")
            || bi.raw_block_name.starts_with("*U");
        let bacc = blk_map.entry(bi.block_name.clone()).or_insert_with(|| BlkAcc {
            count: 0,
            layers: HashSet::new(),
            dynamic_count: 0,
            sample_attribs: Vec::new(),
        });
        bacc.count += 1;
        bacc.layers.insert(bi.layer.clone());
        if is_dyn {
            bacc.dynamic_count += 1;
        }
        if !bi.attribs.is_empty() && bacc.sample_attribs.len() < 5 {
            bacc.sample_attribs.push(bi.attribs.clone());
        }
    }

    let r3 = |v: f64| {
        if v.is_finite() {
            let scaled = v * 1000.0;
            if scaled.is_finite() {
                scaled.round() / 1000.0
            } else {
                v
            }
        } else {
            0.0
        }
    };
    let area_scale = s_mult * s_mult;
    let total_net_area = r3(loop_summary.total_net_area * area_scale);
    let total_gross_area = r3(loop_summary.total_gross_area * area_scale);
    let calibrated_scale = scene.calibrated_scale.clone();
    let (resolved_to_m, scale_source, area_m2_unavailable_reason, emit_unit_warn) =
        resolve_area_m2_calibration(
            explicit_to_m,
            scale_arg,
            scene.units.insunits_code,
            scene.units.to_meters,
            unit_mismatch_warning.as_ref(),
            calibrated_scale.as_ref(),
        );
    let total_net_area_m2 = resolved_to_m.map(|m| r3(total_net_area * m * m));
    let total_net_area_m2_declared = if emit_unit_warn {
        unit_mismatch_warning
            .as_ref()
            .map(|w| r3(total_net_area * w.suggested_area_scale_to_m2))
    } else {
        None
    };
    let unit_mismatch_warning = if emit_unit_warn {
        unit_mismatch_warning
    } else {
        None
    };
    let mut by_block: Vec<BlockStatRow> = blk_map
        .into_iter()
        .map(|(block, acc)| {
            let mut layers: Vec<String> = acc.layers.into_iter().collect();
            layers.sort();
            let canonical_block = if acc.dynamic_count > 0 && !block.starts_with("*U") {
                Some(block.clone())
            } else {
                None
            };
            BlockStatRow {
                block,
                canonical_block,
                count: acc.count,
                layers,
                dynamic_count: acc.dynamic_count,
                sample_attribs: acc.sample_attribs,
            }
        })
        .collect();
    by_block.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.block.cmp(&b.block)));

    let mut by_layer: Vec<LayerStatRow> = ly_map
        .into_iter()
        .map(|(layer, acc)| LayerStatRow {
            layer,
            entity_count: acc.entity_count,
            total_length: r3(acc.total_length * s_mult),
            closed_area: r3(acc.closed_area * area_scale),
            types: acc.types,
        })
        .collect();
    by_layer.sort_by(|a, b| {
        b.entity_count
            .cmp(&a.entity_count)
            .then_with(|| a.layer.cmp(&b.layer))
    });

    Ok(StatsOutput {
        probe,
        active_layout: scene.active_layout.clone(),
        ucs_deg: scene.ucs_deg,
        total_visible_entities: vis_entities,
        total_inserts,
        total_linear_length: r3(total_length * s_mult),
        total_closed_area: total_net_area,
        total_net_area,
        total_gross_area,
        total_net_area_m2,
        total_net_area_m2_declared,
        calibrated_scale,
        scale_source,
        area_m2_unavailable_reason,
        by_block,
        by_layer,
        unit_mismatch_warning,
        depth_truncated_count: scene.depth_truncated_count,
        cycle_refs_count: scene.cycle_refs_count,
        invalid_entities_skipped: scene.invalid_entities_skipped + skipped_nonfinite_len,
        measure_unit: unit_arg.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()),
        measure_scale: scale_arg,
    })
}

#[derive(Serialize, Clone, Debug)]
pub struct SearchHit {
    pub source: &'static str,
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub layer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub suggested_bbox: [f64; 4],
}

#[derive(Serialize, Clone, Debug)]
pub struct SearchOutput {
    pub ok: bool,
    pub query: String,
    pub active_layout: String,
    pub hit_count: usize,
    pub returned_hits: usize,
    pub total: usize,
    pub offset: usize,
    pub returned: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
    pub hits: Vec<SearchHit>,
}

#[inline]
pub(crate) fn canonical_entity_type(raw: &str) -> &str {
    match raw {
        "dim" => "dimension",
        "mleader" => "multileader",
        "native_table" => "acad_table",
        other => other,
    }
}

pub(crate) fn entity_matches_type_filter(actual_etype: &str, allowed_types: &HashSet<String>) -> bool {
    if allowed_types.is_empty() {
        return true;
    }
    let actual = actual_etype.trim().to_ascii_lowercase();
    let canonical = canonical_entity_type(&actual);
    if allowed_types.contains("any_text")
        && matches!(
            canonical,
            "text"
                | "mtext"
                | "attrib"
                | "tolerance"
                | "multileader"
                | "acad_table_cell"
                | "acad_table_field"
                | "acad_proxy_text"
                | "vertical_label"
                | "callout_cluster"
                | "design_note"
        )
    {
        return true;
    }
    allowed_types.iter().any(|t| {
        let low = t.trim().to_ascii_lowercase();
        let want = canonical_entity_type(&low);
        want == canonical || want == actual
    })
}

/// Search an inspected CAD document across texts, vertical labels, dimensions,
/// native tables, grid tables, and design notes, supporting optional spatial/layer/type filters and pagination.
#[allow(clippy::too_many_arguments)]
pub fn search_inspect_output_filtered_paged(
    res: &InspectOutput,
    pattern: &str,
    is_regex: bool,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    types: &[String],
    offset: usize,
    limit: usize,
) -> Result<SearchOutput, String> {
    let norm_bbox = bbox.map(|b| [b[0].min(b[2]), b[1].min(b[3]), b[0].max(b[2]), b[1].max(b[3])]);
    let layer_set: HashSet<String> = layers
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let type_set: HashSet<String> = types
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let span = res
        .bbox
        .as_ref()
        .map(|b| (b.width.max(b.height) * 0.08).max(1e-4))
        .unwrap_or(500.0);
    let re = if is_regex {
        Some(
            regex::RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .map_err(|e| format!("Invalid regex: {e}"))?,
        )
    } else {
        None
    };
    let needle_l = pattern.to_lowercase();
    let matches = |s: &str| -> bool {
        if let Some(ref r) = re {
            r.is_match(s)
        } else {
            s.to_lowercase().contains(&needle_l)
        }
    };
    let in_filter_box = |actual_bb: [f64; 4]| -> bool {
        let Some(nb) = norm_bbox else {
            return true;
        };
        let eps = 1e-4;
        actual_bb[2] >= nb[0] - eps
            && actual_bb[0] <= nb[2] + eps
            && actual_bb[3] >= nb[1] - eps
            && actual_bb[1] <= nb[3] + eps
    };
    let passes_filters = |actual_etype: &str, layer: &str, actual_bb: [f64; 4]| -> bool {
        if !in_filter_box(actual_bb) {
            return false;
        }
        if !layer_set.is_empty() && !layer_set.contains(&layer.trim().to_ascii_lowercase()) {
            return false;
        }
        if !type_set.is_empty() && !entity_matches_type_filter(actual_etype, &type_set) {
            return false;
        }
        true
    };
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let mut hits = Vec::new();

    for t in &res.texts {
        if matches(&t.text) && passes_filters(&t.etype, &t.layer, [t.x, t.y, t.x, t.y]) {
            hits.push(SearchHit {
                source: "TEXT",
                text: t.text.clone(),
                x: r2(t.x),
                y: r2(t.y),
                layer: t.layer.clone(),
                handle: t.handle.clone(),
                suggested_bbox: [
                    r2(t.x - span),
                    r2(t.y - span),
                    r2(t.x + span),
                    r2(t.y + span),
                ],
            });
        }
    }
    for vl in &res.vertical_labels {
        if matches(&vl.text) && passes_filters("VERTICAL_LABEL", &vl.layer, [vl.x, vl.y, vl.x, vl.y]) {
            hits.push(SearchHit {
                source: "VERTICAL_LABEL",
                text: vl.text.clone(),
                x: r2(vl.x),
                y: r2(vl.y),
                layer: vl.layer.clone(),
                handle: None,
                suggested_bbox: [
                    r2(vl.x - span),
                    r2(vl.y - span),
                    r2(vl.x + span),
                    r2(vl.y + span),
                ],
            });
        }
    }
    for cc in &res.callout_clusters {
        let cc_layer = cc.layers.first().map(String::as_str).unwrap_or("");
        let layer_ok = if layer_set.is_empty() {
            true
        } else {
            cc.layers
                .iter()
                .any(|ly| layer_set.contains(&ly.trim().to_ascii_lowercase()))
        };
        if matches(&cc.text)
            && layer_ok
            && in_filter_box(cc.bbox)
            && entity_matches_type_filter("CALLOUT_CLUSTER", &type_set)
        {
            hits.push(SearchHit {
                source: "CALLOUT_CLUSTER",
                text: cc.text.clone(),
                x: r2(cc.x),
                y: r2(cc.y),
                layer: cc_layer.to_string(),
                handle: cc.handles.first().cloned(),
                suggested_bbox: [
                    r2(cc.bbox[0] - span),
                    r2(cc.bbox[1] - span),
                    r2(cc.bbox[2] + span),
                    r2(cc.bbox[3] + span),
                ],
            });
        }
    }
    for d in &res.dims {
        if matches(&d.shown) && passes_filters("DIMENSION", &d.layer, [d.x, d.y, d.x, d.y]) {
            hits.push(SearchHit {
                source: "DIM",
                text: d.shown.clone(),
                x: r2(d.x),
                y: r2(d.y),
                layer: d.layer.clone(),
                handle: d.handle.clone(),
                suggested_bbox: [
                    r2(d.x - span),
                    r2(d.y - span),
                    r2(d.x + span),
                    r2(d.y + span),
                ],
            });
        }
    }
    for tbl in &res.native_tables {
        if !passes_filters("ACAD_TABLE", &tbl.layer, tbl.bbox) {
            continue;
        }
        let title = tbl.table_title.as_deref().unwrap_or("");
        let cx = (tbl.bbox[0] + tbl.bbox[2]) * 0.5;
        let cy = (tbl.bbox[1] + tbl.bbox[3]) * 0.5;
        let sb = [
            r2(tbl.bbox[0]),
            r2(tbl.bbox[1]),
            r2(tbl.bbox[2]),
            r2(tbl.bbox[3]),
        ];
        if !title.is_empty() && matches(title) && !tbl.rows.iter().any(|r| r == title && matches(r)) {
            hits.push(SearchHit {
                source: "NATIVE_TABLE",
                text: title.chars().take(160).collect(),
                x: r2(cx),
                y: r2(cy),
                layer: tbl.layer.clone(),
                handle: tbl.handle.clone(),
                suggested_bbox: sb,
            });
        }
        for row in &tbl.rows {
            if matches(row) {
                hits.push(SearchHit {
                    source: "NATIVE_TABLE",
                    text: row.chars().take(160).collect(),
                    x: r2(cx),
                    y: r2(cy),
                    layer: tbl.layer.clone(),
                    handle: tbl.handle.clone(),
                    suggested_bbox: sb,
                });
            }
        }
    }
    for tbl in &res.grid_tables {
        if !passes_filters("GRID_TABLE", "", tbl.bbox) {
            continue;
        }
        let title = tbl.table_title.as_deref().unwrap_or("");
        let cx = (tbl.bbox[0] + tbl.bbox[2]) * 0.5;
        let cy = (tbl.bbox[1] + tbl.bbox[3]) * 0.5;
        let sb = [
            r2(tbl.bbox[0]),
            r2(tbl.bbox[1]),
            r2(tbl.bbox[2]),
            r2(tbl.bbox[3]),
        ];
        if !title.is_empty() && matches(title) && !tbl.rows.iter().any(|r| r == title && matches(r)) {
            hits.push(SearchHit {
                source: "GRID_TABLE",
                text: title.chars().take(160).collect(),
                x: r2(cx),
                y: r2(cy),
                layer: String::new(),
                handle: tbl.handle.clone(),
                suggested_bbox: sb,
            });
        }
        for row in &tbl.rows {
            if matches(row) {
                hits.push(SearchHit {
                    source: "GRID_TABLE",
                    text: row.chars().take(160).collect(),
                    x: r2(cx),
                    y: r2(cy),
                    layer: String::new(),
                    handle: tbl.handle.clone(),
                    suggested_bbox: sb,
                });
            }
        }
    }
    for note in &res.design_notes {
        if !passes_filters("DESIGN_NOTE", "", note.bbox) {
            continue;
        }
        let cx = (note.bbox[0] + note.bbox[2]) * 0.5;
        let cy = (note.bbox[1] + note.bbox[3]) * 0.5;
        let sb = [
            r2(note.bbox[0]),
            r2(note.bbox[1]),
            r2(note.bbox[2]),
            r2(note.bbox[3]),
        ];
        if matches(&note.header) && !note.lines.iter().any(|l| l == &note.header && matches(l)) {
            hits.push(SearchHit {
                source: "DESIGN_NOTE",
                text: note.header.chars().take(160).collect(),
                x: r2(cx),
                y: r2(cy),
                layer: String::new(),
                handle: None,
                suggested_bbox: sb,
            });
        }
        for line in &note.lines {
            if matches(line) {
                hits.push(SearchHit {
                    source: "DESIGN_NOTE",
                    text: line.chars().take(160).collect(),
                    x: r2(cx),
                    y: r2(cy),
                    layer: String::new(),
                    handle: None,
                    suggested_bbox: sb,
                });
            }
        }
    }

    let hit_count = hits.len();
    let slice_start = offset.min(hit_count);
    let cap = if limit == 0 {
        hit_count - slice_start
    } else {
        limit.max(1)
    };
    let paged_hits: Vec<SearchHit> = hits.into_iter().skip(slice_start).take(cap).collect();
    let returned_hits = paged_hits.len();
    let truncated = slice_start + returned_hits < hit_count;
    let next_offset = if truncated {
        Some(slice_start + returned_hits)
    } else {
        None
    };
    Ok(SearchOutput {
        ok: true,
        query: pattern.to_string(),
        active_layout: res.active_layout.clone(),
        hit_count,
        returned_hits,
        total: hit_count,
        offset: slice_start,
        returned: returned_hits,
        truncated,
        next_offset,
        hits: paged_hits,
    })
}

pub fn search_inspect_output_paged(
    res: &InspectOutput,
    pattern: &str,
    is_regex: bool,
    offset: usize,
    limit: usize,
) -> Result<SearchOutput, String> {
    search_inspect_output_filtered_paged(res, pattern, is_regex, None, &[], &[], offset, limit)
}

pub fn search_inspect_output(
    res: &InspectOutput,
    pattern: &str,
    is_regex: bool,
    limit: usize,
) -> Result<SearchOutput, String> {
    search_inspect_output_paged(res, pattern, is_regex, 0, limit)
}

#[allow(clippy::too_many_arguments)]
pub fn search_file_rs_filtered_paged(
    path: &str,
    pattern: &str,
    is_regex: bool,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    types: &[String],
    offset: usize,
    limit: usize,
) -> Result<SearchOutput, String> {
    let res = inspect_impl(path, layout, auto_rotate)?;
    search_inspect_output_filtered_paged(&res, pattern, is_regex, bbox, layers, types, offset, limit)
}

pub fn search_file_rs_paged(
    path: &str,
    pattern: &str,
    is_regex: bool,
    layout: &str,
    auto_rotate: bool,
    offset: usize,
    limit: usize,
) -> Result<SearchOutput, String> {
    search_file_rs_filtered_paged(path, pattern, is_regex, layout, auto_rotate, None, &[], &[], offset, limit)
}

pub fn search_file_rs(
    path: &str,
    pattern: &str,
    is_regex: bool,
    layout: &str,
    auto_rotate: bool,
    limit: usize,
) -> Result<SearchOutput, String> {
    search_file_rs_paged(path, pattern, is_regex, layout, auto_rotate, 0, limit)
}

#[cfg(feature = "python")]
fn map_err(e: String) -> PyErr {
    if e.starts_with("FileNotFound:") {
        PyFileNotFoundError::new_err(e)
    } else if e.starts_with("EmptyFile:")
        || e.starts_with("Layout '")
        || e.starts_with("Unsupported")
        || e.starts_with("InvalidBBox:")
    {
        PyValueError::new_err(e)
    } else {
        PyRuntimeError::new_err(e)
    }
}

pub const CORE_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-pure-rust-acadrust-0.6.9");

// ---------------------------------------------------------------------------
// PyO3 Module Exports (enabled only with `--features python`)
// ---------------------------------------------------------------------------
#[cfg(feature = "python")]
#[pyfunction]
fn version() -> &'static str {
    CORE_VERSION
}

#[cfg(feature = "python")]
#[pyfunction]
fn probe_file(py: Python<'_>, path: String) -> PyResult<String> {
    let out = py.allow_threads(|| {
        let (_doc, probe) = load_cad_doc(Path::new(&path))?;
        serde_json::to_string(&probe).map_err(|e| e.to_string())
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true))]
fn inspect_file(py: Python<'_>, path: String, layout: &str, auto_rotate: bool) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = py.allow_threads(|| {
        let res = inspect_impl(&path, &layout_owned, auto_rotate)?;
        let vis = res.visible_entities;
        let s = serde_json::to_string(&res).map_err(|e| e.to_string())?;
        drop(res);
        maybe_trim_heap(vis);
        Ok(s)
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true, layer_filter=None, region_bbox=None, unit=None, scale=None))]
fn stats_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
    layer_filter: Option<String>,
    region_bbox: Option<(f64, f64, f64, f64)>,
    unit: Option<String>,
    scale: Option<f64>,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let unit_owned = unit.clone();
    let out = py.allow_threads(|| {
        let res = stats_impl_with_measure_opts(
            &path,
            &layout_owned,
            auto_rotate,
            layer_filter.as_deref(),
            region_bbox,
            unit_owned.as_deref(),
            scale,
        )?;
        let vis = res.total_visible_entities;
        let s = serde_json::to_string(&res).map_err(|e| e.to_string())?;
        drop(res);
        maybe_trim_heap(vis);
        Ok(s)
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
fn clear_cache() {
    clear_cad_doc_cache();
    render::clear_rust_doc_cache();
    render::clear_font_caches();
    pdf_export::clear_krilla_font_cache();
    scene_ir::clear_scene_cache();
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, out_path, layout="auto", auto_rotate=true, theme="color", bbox=None, max_px=980, max_kb=98, font_path=None, ctb_path=None, coord_grid=false))]
fn render_file(
    py: Python<'_>,
    path: String,
    out_path: String,
    layout: &str,
    auto_rotate: bool,
    theme: &str,
    bbox: Option<(f64, f64, f64, f64)>,
    max_px: u32,
    max_kb: usize,
    font_path: Option<String>,
    ctb_path: Option<String>,
    coord_grid: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            render::render_file_ex(
                &path,
                &out_path,
                &layout_owned,
                auto_rotate,
                &theme_owned,
                bbox,
                max_px,
                max_kb,
                font_path.as_deref(),
                ctb_path.as_deref(),
                coord_grid,
            )
        }));
        match res {
            Err(_) => Err("Rust renderer panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => {
                let vis = outcome.visible_entities;
                let s = serde_json::to_string(&outcome).map_err(|e| e.to_string())?;
                maybe_trim_heap(vis);
                Ok(s)
            }
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, out_path, layout="auto", auto_rotate=true, theme="color", bbox=None, font_path=None, ctb_path=None, coord_grid=false))]
fn export_pdf_file(
    py: Python<'_>,
    path: String,
    out_path: String,
    layout: &str,
    auto_rotate: bool,
    theme: &str,
    bbox: Option<(f64, f64, f64, f64)>,
    font_path: Option<String>,
    ctb_path: Option<String>,
    coord_grid: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            pdf_export::export_pdf_impl(
                &path,
                &out_path,
                &layout_owned,
                auto_rotate,
                &theme_owned,
                bbox,
                font_path.as_deref(),
                ctb_path.as_deref(),
                coord_grid,
            )
        }));
        match res {
            Err(_) => Err("Rust PDF exporter panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => {
                let s = serde_json::to_string(&outcome).map_err(|e| e.to_string())?;
                Ok(s)
            }
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true, export_dir=None, export_pdf=None, theme="color", max_px=980, max_kb=98))]
fn frames_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
    export_dir: Option<String>,
    export_pdf: Option<String>,
    theme: &str,
    max_px: u32,
    max_kb: usize,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            topology::frames_impl(
                &path,
                &layout_owned,
                auto_rotate,
                export_dir.as_deref(),
                export_pdf.as_deref(),
                &theme_owned,
                max_px,
                max_kb,
            )
        }));
        match res {
            Err(_) => Err("Rust frames panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true, gap_tol=None))]
fn audit_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
    gap_tol: Option<f64>,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| match gap_tol {
            Some(gt) => topology::audit_impl_ex(&path, &layout_owned, auto_rotate, gt),
            None => topology::audit_impl(&path, &layout_owned, auto_rotate),
        }));
        match res {
            Err(_) => Err("Rust audit panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path_a, path_b, layout="auto", auto_rotate=true, tol=None, redline_pdf=None, redline_jpg=None, auto_align=false))]
#[allow(clippy::too_many_arguments)]
fn diff_files(
    py: Python<'_>,
    path_a: String,
    path_b: String,
    layout: &str,
    auto_rotate: bool,
    tol: Option<f64>,
    redline_pdf: Option<String>,
    redline_jpg: Option<String>,
    auto_align: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            topology::diff_impl_opts(
                &path_a,
                &path_b,
                &layout_owned,
                auto_rotate,
                tol,
                redline_pdf.as_deref(),
                redline_jpg.as_deref(),
                auto_align,
            )
        }));
        match res {
            Err(_) => Err("Rust diff panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, out_dir, layout="auto", auto_rotate=true, theme="color", min_zoom=0, max_zoom=4, tile_size=256, format="png", epsg=None, font_path=None, ctb_path=None, gcps=None))]
#[allow(clippy::too_many_arguments)]
fn generate_tiles_json(
    py: Python<'_>,
    path: String,
    out_dir: String,
    layout: &str,
    auto_rotate: bool,
    theme: &str,
    min_zoom: u32,
    max_zoom: u32,
    tile_size: u32,
    format: &str,
    epsg: Option<u32>,
    font_path: Option<String>,
    ctb_path: Option<String>,
    gcps: Option<Vec<String>>,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let format_owned = format.to_string();
    let mut parsed_gcps = Vec::new();
    if let Some(raw_gcps) = gcps {
        for raw in raw_gcps {
            parsed_gcps.push(tiles::parse_gcp_arg(&raw).map_err(map_err)?);
        }
    }
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            tiles::generate_tiles_with_opts_rs(
                &path,
                &out_dir,
                &layout_owned,
                auto_rotate,
                &theme_owned,
                min_zoom,
                max_zoom,
                tile_size,
                &format_owned,
                epsg,
                font_path.as_deref(),
                ctb_path.as_deref(),
                None,
                &parsed_gcps,
            )
        }));
        match res {
            Err(_) => Err("Rust tile generator panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, sample_bbox, layout="auto", auto_rotate=true, min_score=0.85, allow_scale=false, allow_mirror=false, layers=None, limit=200))]
#[allow(clippy::too_many_arguments)]
fn match_symbol_json(
    py: Python<'_>,
    path: String,
    sample_bbox: (f64, f64, f64, f64),
    layout: &str,
    auto_rotate: bool,
    min_score: f64,
    allow_scale: bool,
    allow_mirror: bool,
    layers: Option<Vec<String>>,
    limit: usize,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let layer_vec = layers.unwrap_or_default();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            symbol_match::match_symbol_file_rs(
                &path,
                [sample_bbox.0, sample_bbox.1, sample_bbox.2, sample_bbox.3],
                &layout_owned,
                auto_rotate,
                min_score,
                allow_scale,
                allow_mirror,
                &layer_vec,
                limit,
            )
        }));
        match res {
            Err(_) => Err("Rust match_symbol panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, export_cad_dir, cad_format="dwg", layout="auto", auto_rotate=true))]
fn export_frames_cad_json(
    py: Python<'_>,
    path: String,
    export_cad_dir: String,
    cad_format: &str,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let fmt_owned = cad_format.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            batch_frames::export_frames_unified_with_cad_rs(
                &path,
                &layout_owned,
                auto_rotate,
                None,
                None,
                Some(&export_cad_dir),
                &fmt_owned,
                "color",
                980,
                98,
                None,
                None,
                false,
            )
        }));
        match res {
            Err(_) => Err("Rust export_frames_cad panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true))]
fn axes_json(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            domains::aec::extract_axis_grid_rs(&path, &layout_owned, auto_rotate)
        }));
        match res {
            Err(_) => Err("Rust axes panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true))]
fn cross_check_json(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            domains::aec::cross_check_schedule_rs(&path, &layout_owned, auto_rotate)
        }));
        match res {
            Err(_) => Err("Rust cross_check panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (files, layout="auto", auto_rotate=true, base_layers=None, other_layers=None, clash_tol=0.0, limit=200))]
#[allow(clippy::too_many_arguments)]
fn overlay_check_json(
    py: Python<'_>,
    files: Vec<String>,
    layout: &str,
    auto_rotate: bool,
    base_layers: Option<Vec<String>>,
    other_layers: Option<Vec<String>>,
    clash_tol: f64,
    limit: usize,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let bl = base_layers.unwrap_or_default();
    let ol = other_layers.unwrap_or_default();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            domains::aec::overlay_check_rs(&files, &layout_owned, auto_rotate, &bl, &ol, clash_tol, limit)
        }));
        match res {
            Err(_) => Err("Rust overlay_check panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true))]
fn pmi_json(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            domains::mcad::extract_pmi_rs(&path, &layout_owned, auto_rotate)
        }));
        match res {
            Err(_) => Err("Rust pmi panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true))]
fn detect_frames_json(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            batch_frames::detect_frames_rs(&path, &layout_owned, auto_rotate)
        }));
        match res {
            Err(_) => Err("Rust detect_frames panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, out_dir, layout="auto", auto_rotate=true, theme="color", max_px=1200, max_kb=150, export_pdf=false, ctb_path=None, font_path=None, grid=false))]
#[allow(clippy::too_many_arguments)]
fn split_frames_json(
    py: Python<'_>,
    path: String,
    out_dir: String,
    layout: &str,
    auto_rotate: bool,
    theme: &str,
    max_px: u32,
    max_kb: usize,
    export_pdf: bool,
    ctb_path: Option<String>,
    font_path: Option<String>,
    grid: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            batch_frames::split_frames_export_rs(
                &path,
                &out_dir,
                &layout_owned,
                auto_rotate,
                &theme_owned,
                max_px,
                max_kb,
                export_pdf,
                ctb_path.as_deref(),
                font_path.as_deref(),
                grid,
            )
        }));
        match res {
            Err(_) => Err("Rust split_frames panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (input_dir, out_dir, recursive=false, layout="auto", auto_rotate=true, max_files=None))]
fn batch_catalog_json(
    py: Python<'_>,
    input_dir: String,
    out_dir: String,
    recursive: bool,
    layout: &str,
    auto_rotate: bool,
    max_files: Option<usize>,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            batch_frames::batch_catalog_rs(
                &input_dir,
                &out_dir,
                recursive,
                &layout_owned,
                auto_rotate,
                max_files,
            )
        }));
        match res {
            Err(_) => Err("Rust batch_catalog panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (catalog_dir, query, is_regex=false, limit=50))]
fn search_catalog_json(
    py: Python<'_>,
    catalog_dir: String,
    query: String,
    is_regex: bool,
    limit: usize,
) -> PyResult<String> {
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            batch_frames::search_catalog_rs(&catalog_dir, &query, is_regex, limit)
        }));
        match res {
            Err(_) => Err("Rust search_catalog panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, out_path, layout="auto", auto_rotate=true, theme="color", bbox=None, max_px=1600, ctb_path=None))]
#[allow(clippy::too_many_arguments)]
fn export_svg_json(
    py: Python<'_>,
    path: String,
    out_path: String,
    layout: &str,
    auto_rotate: bool,
    theme: &str,
    bbox: Option<(f64, f64, f64, f64)>,
    max_px: u32,
    ctb_path: Option<String>,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let theme_owned = theme.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            svg_labels::export_svg_rs(
                &path,
                &out_path,
                &layout_owned,
                auto_rotate,
                &theme_owned,
                bbox,
                max_px,
                ctb_path.as_deref(),
            )
        }));
        match res {
            Err(_) => Err("Rust export_svg panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, out_json_path, layout="auto", auto_rotate=true, bbox=None, rendered_width=1200, rendered_height=900, rendered_bbox=(0.0, 0.0, 100.0, 100.0)))]
#[allow(clippy::too_many_arguments)]
fn export_labels_json(
    py: Python<'_>,
    path: String,
    out_json_path: String,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<(f64, f64, f64, f64)>,
    rendered_width: u32,
    rendered_height: u32,
    rendered_bbox: (f64, f64, f64, f64),
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let rb = [rendered_bbox.0, rendered_bbox.1, rendered_bbox.2, rendered_bbox.3];
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            svg_labels::export_labels_json_rs(
                &path,
                &out_json_path,
                &layout_owned,
                auto_rotate,
                bbox,
                rendered_width,
                rendered_height,
                rb,
            )
        }));
        match res {
            Err(_) => Err("Rust export_labels panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", auto_rotate=true))]
fn compute_health_json(
    py: Python<'_>,
    path: String,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let layout_owned = layout.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            health_annotate::compute_health_rs(&path, &layout_owned, auto_rotate)
        }));
        match res {
            Err(_) => Err("Rust compute_health panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (input_path, out_dxf_path, notes_json="[]", include_audit_anomalies=false, layer_name=None, layout="auto", auto_rotate=true))]
#[allow(clippy::too_many_arguments)]
fn annotate_review_dxf_json(
    py: Python<'_>,
    input_path: String,
    out_dxf_path: String,
    notes_json: &str,
    include_audit_anomalies: bool,
    layer_name: Option<String>,
    layout: &str,
    auto_rotate: bool,
) -> PyResult<String> {
    let trimmed = notes_json.trim();
    let notes: Vec<health_annotate::ReviewAnnotation> = if trimmed.is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(trimmed)
            .map_err(|e| PyValueError::new_err(format!("Invalid notes_json: {e}")))?
    };
    let layout_owned = layout.to_string();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            health_annotate::annotate_review_dxf_with_opts(
                &input_path,
                &out_dxf_path,
                &notes,
                include_audit_anomalies,
                layer_name.as_deref(),
                &layout_owned,
                auto_rotate,
            )
        }));
        match res {
            Err(_) => Err("Rust annotate_review_dxf panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", bbox=None, layers=None, types=None, block_name=None, include_points=false, limit=200, auto_rotate=true, offset=0))]
#[allow(clippy::too_many_arguments)]
fn query_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    bbox: Option<(f64, f64, f64, f64)>,
    layers: Option<Vec<String>>,
    types: Option<Vec<String>>,
    block_name: Option<String>,
    include_points: bool,
    limit: usize,
    auto_rotate: bool,
    offset: usize,
) -> PyResult<String> {
    if let Some(b) = bbox {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err(PyValueError::new_err(
                "InvalidBBox: bbox coordinates must be finite",
            ));
        }
    }
    let layout_owned = layout.to_string();
    let bb = bbox.map(|b| [b.0, b.1, b.2, b.3]);
    let layer_vec = layers.unwrap_or_default();
    let type_vec = types.unwrap_or_default();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            scene_ir::query_scene_entities_rs_paged(
                &path,
                &layout_owned,
                auto_rotate,
                bb,
                &layer_vec,
                &type_vec,
                block_name.as_deref(),
                include_points,
                offset,
                limit,
            )
        }));
        match res {
            Err(_) => Err("Rust query_file panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", block_filter=None, bbox=None, layer_filter=None, limit=500, auto_rotate=true, offset=0))]
#[allow(clippy::too_many_arguments)]
fn block_instances_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    block_filter: Option<String>,
    bbox: Option<(f64, f64, f64, f64)>,
    layer_filter: Option<String>,
    limit: usize,
    auto_rotate: bool,
    offset: usize,
) -> PyResult<String> {
    if let Some(b) = bbox {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err(PyValueError::new_err(
                "InvalidBBox: bbox coordinates must be finite",
            ));
        }
    }
    let layout_owned = layout.to_string();
    let bb = bbox.map(|b| [b.0, b.1, b.2, b.3]);
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            scene_ir::list_block_instances_rs_paged(
                &path,
                &layout_owned,
                auto_rotate,
                block_filter.as_deref(),
                bb,
                layer_filter.as_deref(),
                offset,
                limit,
            )
        }));
        match res {
            Err(_) => {
                Err("Rust block_instances_file panicked safely inside catch_unwind".to_string())
            }
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature = (path, layout="auto", layers=None, bbox=None, min_area=0.0, include_vertices=true, limit=200, auto_rotate=true, unit=None, scale=None))]
#[allow(clippy::too_many_arguments)]
fn loops_file(
    py: Python<'_>,
    path: String,
    layout: &str,
    layers: Option<Vec<String>>,
    bbox: Option<(f64, f64, f64, f64)>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    auto_rotate: bool,
    unit: Option<String>,
    scale: Option<f64>,
) -> PyResult<String> {
    if let Some(b) = bbox {
        if !(b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite()) {
            return Err(PyValueError::new_err(
                "InvalidBBox: bbox coordinates must be finite",
            ));
        }
    }
    let layout_owned = layout.to_string();
    let layer_vec = layers.unwrap_or_default();
    let bb = bbox.map(|b| [b.0, b.1, b.2, b.3]);
    let unit_owned = unit.clone();
    let out = py.allow_threads(|| {
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            scene_ir::extract_closed_loops_rs_with_unit_scale(
                &path,
                &layout_owned,
                auto_rotate,
                &layer_vec,
                bb,
                min_area,
                include_vertices,
                limit,
                unit_owned.as_deref(),
                scale,
            )
        }));
        match res {
            Err(_) => Err("Rust loops_file panicked safely inside catch_unwind".to_string()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(outcome)) => serde_json::to_string(&outcome).map_err(|e| e.to_string()),
        }
    });
    out.map_err(map_err)
}

#[cfg(feature = "python")]
#[pymodule]
fn _rust_core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(version, m)?)?;
    m.add_function(wrap_pyfunction!(clear_cache, m)?)?;
    m.add_function(wrap_pyfunction!(probe_file, m)?)?;
    m.add_function(wrap_pyfunction!(inspect_file, m)?)?;
    m.add_function(wrap_pyfunction!(stats_file, m)?)?;
    m.add_function(wrap_pyfunction!(query_file, m)?)?;
    m.add_function(wrap_pyfunction!(block_instances_file, m)?)?;
    m.add_function(wrap_pyfunction!(loops_file, m)?)?;
    m.add_function(wrap_pyfunction!(render_file, m)?)?;
    m.add_function(wrap_pyfunction!(export_pdf_file, m)?)?;
    m.add_function(wrap_pyfunction!(frames_file, m)?)?;
    m.add_function(wrap_pyfunction!(audit_file, m)?)?;
    m.add_function(wrap_pyfunction!(diff_files, m)?)?;
    m.add_function(wrap_pyfunction!(generate_tiles_json, m)?)?;
    m.add_function(wrap_pyfunction!(match_symbol_json, m)?)?;
    m.add_function(wrap_pyfunction!(export_frames_cad_json, m)?)?;
    m.add_function(wrap_pyfunction!(axes_json, m)?)?;
    m.add_function(wrap_pyfunction!(cross_check_json, m)?)?;
    m.add_function(wrap_pyfunction!(overlay_check_json, m)?)?;
    m.add_function(wrap_pyfunction!(pmi_json, m)?)?;
    m.add_function(wrap_pyfunction!(detect_frames_json, m)?)?;
    m.add_function(wrap_pyfunction!(split_frames_json, m)?)?;
    m.add_function(wrap_pyfunction!(batch_catalog_json, m)?)?;
    m.add_function(wrap_pyfunction!(search_catalog_json, m)?)?;
    m.add_function(wrap_pyfunction!(export_svg_json, m)?)?;
    m.add_function(wrap_pyfunction!(export_labels_json, m)?)?;
    m.add_function(wrap_pyfunction!(compute_health_json, m)?)?;
    m.add_function(wrap_pyfunction!(annotate_review_dxf_json, m)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{MText, Text};
    use acadrust::Vector3;

    fn fanout_dxf(fan: usize, levels: usize) -> String {
        let mut blocks = String::new();
        for i in 0..=levels {
            let mut body = String::new();
            if i < levels {
                for k in 0..fan {
                    body.push_str(&format!("0\nINSERT\n8\n0\n2\nF{}\n10\n{}\n20\n0\n30\n0\n", i + 1, k));
                }
            } else {
                body.push_str("0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1\n21\n0\n31\n0\n");
            }
            blocks.push_str(&format!(
                "0\nBLOCK\n8\n0\n2\nF{i}\n70\n0\n10\n0\n20\n0\n30\n0\n3\nF{i}\n1\n\n{body}0\nENDBLK\n8\n0\n"
            ));
        }
        format!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n\
             0\nSECTION\n2\nENTITIES\n0\nINSERT\n8\n0\n2\nF0\n10\n0\n20\n0\n30\n0\n0\nENDSEC\n0\nEOF\n"
        )
    }

    #[test]
    fn test_expansion_budget_rejects_nested_block_bomb_and_accepts_normal_nesting() {
        let dir = std::env::temp_dir().join(format!("cadpeek_budget_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 4^12 = 16.7M leaf entities from a ~2.5 KB file: must fail fast, not allocate.
        let bomb = dir.join("bomb.dxf");
        std::fs::write(&bomb, fanout_dxf(4, 12)).unwrap();
        let t0 = std::time::Instant::now();
        let err = load_cad_doc(&bomb).err().expect("bomb must be rejected");
        assert!(err.contains("ExpansionBudgetExceeded"), "{err}");
        assert!(t0.elapsed().as_secs_f64() < 5.0, "guard must be cheap");
        // 4^5 = 1024 leaves: legitimate nesting must still load.
        let ok = dir.join("ok.dxf");
        std::fs::write(&ok, fanout_dxf(4, 5)).unwrap();
        let (doc, _) = load_cad_doc(&ok).expect("normal nesting loads");
        let est = estimate_expanded_entities(&doc);
        assert!(est >= 1024 && est < 5_000, "estimate {est}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase1_consistency_determinism_stitch_depth_and_instances() {
        let dir = std::env::temp_dir().join(format!("cadpeek_phase1_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        // 1. Repeated block insertions -> distinct insert_handle_path, plus multiline MTEXT parity
        let blk_dxf = dir.join("instances_and_mtext.dxf");
        let dxf_body = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
            "0\nSECTION\n2\nBLOCKS\n",
            "0\nBLOCK\n8\n0\n2\nUNIT_BLK\n70\n0\n10\n0\n20\n0\n30\n0\n3\nUNIT_BLK\n1\n\n",
            "0\nTEXT\n8\n0\n10\n1\n20\n1\n30\n0\n40\n2.5\n1\nPUMP\n",
            "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n10\n21\n0\n31\n0\n",
            "0\nENDBLK\n8\n0\n",
            "0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
            "0\nINSERT\n8\n0\n2\nUNIT_BLK\n10\n0\n20\n0\n30\n0\n",
            "0\nINSERT\n8\n0\n2\nUNIT_BLK\n10\n50\n20\n0\n30\n0\n",
            "0\nMTEXT\n8\n0\n10\n0\n20\n30\n30\n0\n40\n3.0\n1\nLineA\\PLineB\n",
            // Two overlapping identical TEXTs (distinct handles) must remain lossless in both inspect & query
            "0\nTEXT\n8\n0\n10\n20\n20\n20\n30\n0\n40\n2.5\n1\nDUP_LABEL\n",
            "0\nTEXT\n8\n0\n10\n20\n20\n20\n30\n0\n40\n2.5\n1\nDUP_LABEL\n",
            // Collinear DIMENSION entities (6, 5, 5) must NOT be fabricated into STITCHED_TOKEN "655"
            "0\nDIMENSION\n8\n0\n10\n0\n20\n0\n30\n0\n11\n100\n21\n10\n31\n0\n70\n32\n1\n6\n13\n0\n23\n0\n33\n0\n14\n6\n24\n0\n34\n0\n",
            "0\nDIMENSION\n8\n0\n10\n0\n20\n0\n30\n0\n11\n100\n21\n13\n31\n0\n70\n32\n1\n5\n13\n0\n23\n0\n33\n0\n14\n5\n24\n0\n34\n0\n",
            "0\nDIMENSION\n8\n0\n10\n0\n20\n0\n30\n0\n11\n100\n21\n16\n31\n0\n70\n32\n1\n5\n13\n0\n23\n0\n33\n0\n14\n5\n24\n0\n34\n0\n",
            // Top-level ATTDEF template must NOT pollute physical inspect.texts / query ANY_TEXT
            "0\nATTDEF\n8\n0\n10\n0\n20\n60\n30\n0\n40\n2.5\n1\nTEMPLATE_VAL\n3\nPROMPT\n2\nTMPL_TAG\n70\n0\n",
            // Collinear single-char numeric TEXTs ('7','8','4') stitch into STITCHED_TOKEN "784":
            // counted in stitched_tokens_total and queryable via --type STITCHED_TOKEN, NOT mixed into physical ANY_TEXT
            "0\nTEXT\n8\n0\n10\n40\n20\n40\n30\n0\n40\n3.0\n1\n7\n",
            "0\nTEXT\n8\n0\n10\n42\n20\n40\n30\n0\n40\n3.0\n1\n8\n",
            "0\nTEXT\n8\n0\n10\n44\n20\n40\n30\n0\n40\n3.0\n1\n4\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        std::fs::write(&blk_dxf, dxf_body).unwrap();
        let p_str = blk_dxf.to_string_lossy().to_string();

        let ins = inspect_impl(&p_str, "Model", false).unwrap();
        let q = crate::scene_ir::query_scene_entities_rs_opts(
            &p_str,
            "Model",
            false,
            None,
            &[],
            &["ANY_TEXT".to_string()],
            None,
            false,
            1000,
        )
        .unwrap();

        // Physical texts only: 2 PUMP + 1 MTEXT + 2 DUP_LABEL + 3 single-char TEXT ('7','8','4') = 8
        // (ATTDEF template & synthetic STITCHED_TOKEN excluded from physical texts_total / ANY_TEXT)
        assert_eq!(ins.texts.len(), q.total, "inspect.texts vs query ANY_TEXT total mismatch");
        assert_eq!(q.total, 8);
        assert_eq!(ins.stitched_tokens_total, 1);
        assert!(!ins.texts.iter().any(|t| t.etype == "STITCHED_TOKEN" || t.etype == "ATTDEF"));
        assert!(!q.entities.iter().any(|e| e.etype == "STITCHED_TOKEN" || e.etype == "ATTDEF"));
        // Explicit queries still retrieve derived STITCHED_TOKEN and template ATTDEF
        let q_st = crate::scene_ir::query_scene_entities_rs_opts(
            &p_str, "Model", false, None, &[], &["STITCHED_TOKEN".to_string()], None, false, 100,
        )
        .unwrap();
        assert_eq!(q_st.total, 1);
        assert_eq!(q_st.entities[0].text.as_deref(), Some("784"));
        let q_ad = crate::scene_ir::query_scene_entities_rs_opts(
            &p_str, "Model", false, None, &[], &["ATTDEF".to_string()], None, false, 100,
        )
        .unwrap();
        assert_eq!(q_ad.total, 1);
        assert_eq!(q_ad.entities[0].text.as_deref(), Some("TEMPLATE_VAL"));
        // Multiline MTEXT preserves '\n' identically in inspect and query
        assert!(ins.texts.iter().any(|t| t.text == "LineA\nLineB"));
        assert!(q.entities.iter().any(|e| e.text.as_deref() == Some("LineA\nLineB")));
        // Repeated block instances have distinct insert_handle_path
        let pump_paths: HashSet<Vec<String>> = q
            .entities
            .iter()
            .filter(|e| e.text.as_deref() == Some("PUMP"))
            .map(|e| e.insert_handle_path.clone())
            .collect();
        assert_eq!(pump_paths.len(), 2, "repeated INSERTs must yield distinct insert_handle_path");
        assert!(pump_paths.iter().all(|p| p.len() == 1 && !p[0].is_empty()));

        // 2. Measure serialization is byte-for-byte deterministic across runs
        let s1 = serde_json::to_string(&stats_impl(&p_str, "Model", false, None, None).unwrap()).unwrap();
        let s2 = serde_json::to_string(&stats_impl(&p_str, "Model", false, None, None).unwrap()).unwrap();
        assert_eq!(s1, s2);

        // 3. Deep block nesting (200 levels) agrees across inspect.bbox, query, and measure (all 64 levels)
        let mut blocks = String::new();
        for i in 0..200usize {
            let next = if i < 199 {
                format!("0\nINSERT\n8\n0\n2\nN{}\n10\n0.1\n20\n0\n30\n0\n", i + 1)
            } else {
                String::new()
            };
            blocks.push_str(&format!(
                "0\nBLOCK\n8\n0\n2\nN{i}\n70\n0\n10\n0\n20\n0\n30\n0\n3\nN{i}\n1\n\n\
                 0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1\n21\n0\n31\n0\n{next}0\nENDBLK\n8\n0\n"
            ));
        }
        let deep_dxf = dir.join("deep200.dxf");
        std::fs::write(
            &deep_dxf,
            format!(
                "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n\
                 0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n\
                 0\nSECTION\n2\nENTITIES\n0\nINSERT\n8\n0\n2\nN0\n10\n0\n20\n0\n30\n0\n0\nENDSEC\n0\nEOF\n"
            ),
        )
        .unwrap();
        let dp = deep_dxf.to_string_lossy().to_string();
        let dins = inspect_impl(&dp, "Model", false).unwrap();
        let dq = crate::scene_ir::query_scene_entities_rs_opts(
            &dp, "Model", false, None, &[], &[], None, false, 1000,
        )
        .unwrap();
        let dstat = stats_impl(&dp, "Model", false, None, None).unwrap();
        assert_eq!(dq.total, MAX_BLOCK_DEPTH);
        assert!((dstat.total_linear_length - (MAX_BLOCK_DEPTH as f64)).abs() < 1e-3);
        let expected_w = (MAX_BLOCK_DEPTH - 1) as f64 * 0.1 + 1.0; // 6.3 + 1.0 = 7.3
        let bb = dins.bbox.expect("deep bbox");
        assert!(
            (bb.width - expected_w).abs() < 1e-3,
            "inspect.bbox width {} != expected 64-level width {}",
            bb.width,
            expected_w
        );
        assert_eq!(dins.depth_truncated_count, 1);
        assert_eq!(dq.depth_truncated_count, 1);
        assert_eq!(dstat.depth_truncated_count, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_single_text_and_mtext_visual_bbox() {
        let doc = CadDocument::new();
        let blk_bboxes = HashMap::new();

        let mut t = Text::default();
        t.value = "SHX_TITLE_123".to_string();
        t.insertion_point = Vector3::new(100.0, 200.0, 0.0);
        t.height = 10.0;
        t.width_factor = 0.85;
        t.rotation = 0.0;
        let te = EntityType::Text(t.clone());
        let tb = entity_bbox_rotated(&doc, &te, &blk_bboxes, 1.0, 0.0, false).unwrap();
        assert!(tb.2 - tb.0 > 40.0, "expected non-zero text width, got {:?}", tb);
        assert!((tb.3 - tb.1 - 10.0).abs() < 1e-6, "expected height 10, got {:?}", tb);

        // Rotated 90 deg: width becomes Y span, height becomes X span
        t.rotation = std::f64::consts::FRAC_PI_2;
        let te_rot = EntityType::Text(t);
        let tb_rot = entity_bbox_rotated(&doc, &te_rot, &blk_bboxes, 1.0, 0.0, false).unwrap();
        assert!(tb_rot.3 - tb_rot.1 > 40.0, "expected rotated Y span > 40, got {:?}", tb_rot);
        assert!((tb_rot.2 - tb_rot.0 - 10.0).abs() < 1e-6, "expected rotated X span == 10, got {:?}", tb_rot);

        // Single-TEXT smart bbox must not collapse to zero area
        let sb = compute_smart_bbox_rs(&[tb]).unwrap();
        assert!(sb.width > 40.0 && sb.height >= 10.0);

        let mut m = MText::default();
        m.value = "LINE1\\PLINE2".to_string();
        m.insertion_point = Vector3::new(10.0, 20.0, 0.0);
        m.height = 5.0;
        m.rectangle_width = 0.0;
        let me = EntityType::MText(Box::new(m));
        let mb = entity_bbox_rotated(&doc, &me, &blk_bboxes, 1.0, 0.0, false).unwrap();
        assert!(mb.2 - mb.0 > 10.0 && mb.3 - mb.1 >= 5.0, "expected non-zero mtext box, got {:?}", mb);
    }

    #[test]
    fn test_decode_cad_text_with_font_and_mtext_strip() {
        assert_eq!(decode_cad_text_with_font_rs("\u{0082}12", "tssdeng.shx"), "Φ(Ⅰ)12");
        assert_eq!(decode_cad_text_with_font_rs("\u{0082}12", "arial.ttf"), "\u{0082}12");
        assert_eq!(decode_cad_text_rs("%%13012"), "Φ(Ⅰ)12");

        let stripped = strip_mtext_formatting(r"{\h0.7x;\w1.2;\t0.5;\q15;\a1;\n1;\x2;\s3^ ;LINE1\PLINE2}");
        assert!(stripped.contains("³LINE1\nLINE2"), "got {stripped:?}");
    }

    #[test]
    fn test_mirrored_arc_bbox_no_double_negation() {
        use acadrust::entities::Arc;
        let doc = CadDocument::new();
        let blk_bboxes = HashMap::new();
        let mut a = Arc::default();
        a.center = Vector3::new(100.0, 20.0, 0.0);
        a.radius = 10.0;
        a.start_angle = 0.0;
        a.end_angle = std::f64::consts::PI;
        a.normal = Vector3::new(0.0, 0.0, -1.0);
        let ae = EntityType::Arc(a);
        let bb = entity_bbox_rotated(&doc, &ae, &blk_bboxes, 1.0, 0.0, true).unwrap();
        // With normal.z = -1, center OCS (100, 20) maps to WCS (-100, 20); arc radius 10 spans [-110, -90].
        assert!(bb.0 <= -109.0 && bb.2 >= -91.0 && bb.2 <= -89.0, "unexpected arc bbox: {:?}", bb);
    }

    #[test]
    fn test_dim_override_and_multilingual_title_block() {
        assert_eq!(format_dim_override_text("L=<>mm", 125.0), "L=125mm");
        assert_eq!(format_dim_override_text("Ø<>", 24.5), "Ø24.5");
        assert_eq!(format_dim_override_text("<> (TYP)", 10.0), "10 (TYP)");

        let gt = GridTableItem {
            source: "line_grid",
            table_title: None,
            bbox: [600.0, 0.0, 840.0, 120.0],
            row_count: 3,
            col_count: 2,
            cell_count: 6,
            rows: vec![
                "PROJECT  |  Alpha Substation".to_string(),
                "TITLE  |  General Arrangement".to_string(),
                "DWG NO  |  E-101".to_string(),
            ],
            grid: vec![
                vec!["PROJECT".to_string(), "Alpha Substation".to_string()],
                vec!["TITLE".to_string(), "General Arrangement".to_string()],
                vec!["DWG NO".to_string(), "E-101".to_string()],
                vec!["SCALE".to_string(), "1:50".to_string()],
                vec!["DATE".to_string(), "2026-12-01".to_string()],
            ],
            cells: Vec::new(),
            handle: None,
            space: None,
            angle_deg: None,
        };
        let sheet_bb = BBoxDict::from_bounds(0.0, 0.0, 840.0, 594.0);
        let tb = extract_title_block_rs(&[], &[gt], Some(&sheet_bb)).expect("English title block");
        assert_eq!(tb.drawing_no.as_deref(), Some("E-101"));
        assert_eq!(tb.drawing_title.as_deref(), Some("General Arrangement"));
        assert_eq!(tb.project.as_deref(), Some("Alpha Substation"));
        assert_eq!(tb.scale.as_deref(), Some("1:50"));
        assert_eq!(tb.date.as_deref(), Some("2026-12-01"));
        assert!(!tb.title_block_raw_cells.is_empty());
    }

    #[test]
    fn test_search_inspect_output_returns_all_table_rows_and_handles() {
        let probe = ProbeInfo {
            version_code: Some("AC1024".to_string()),
            tianzheng_suspected: false,
            tianzheng_markers: Vec::new(),
            file_size_bytes: 128,
            skipped_records: 0,
            recovered_errors: 0,
            unknown_entities: 0,
            extended_entities: 0,
            diag_count: 0,
            invalid_entities: 0,
            invalid_entity_samples: Vec::new(),
        };
        let out = InspectOutput {
            probe,
            active_layout: "Model".to_string(),
            raw_layout: "Model".to_string(),
            ucs_deg: 0.0,
            visible_entities: 5,
            bbox: Some(BBoxDict::from_bounds(0.0, 0.0, 500.0, 500.0)),
            sheet_bbox: Some(BBoxDict::from_bounds(0.0, 0.0, 500.0, 500.0)),
            extents_bbox: Some(BBoxDict::from_bounds(0.0, 0.0, 500.0, 500.0)),
            bbox_outliers_excluded: 0,
            layouts: Vec::new(),
            rich_other_layouts: Vec::new(),
            other_layouts: Vec::new(),
            entity_types: BTreeMap::new(),
            layers_counts: BTreeMap::new(),
            aci_counts: BTreeMap::new(),
            texts: vec![TextItem {
                x: 10.0,
                y: 20.0,
                cx: 10.0,
                cy: 20.0,
                text: "M10 BOLT".to_string(),
                etype: "TEXT".to_string(),
                layer: "A-DETAIL".to_string(),
                aci: 7,
                height: 3.0,
                handle: Some("1A".to_string()),
            }],
            text_rows: Vec::new(),
            vertical_labels: Vec::new(),
            callout_clusters: Vec::new(),
            dims: vec![DimItem {
                x: 50.0,
                y: 60.0,
                shown: "M10 x 40".to_string(),
                override_txt: String::new(),
                measured_cad: Some(40.0),
                layer: "A-DIM".to_string(),
                aci: 3,
                handle: Some("2B".to_string()),
                ..Default::default()
            }],
            native_tables: vec![NativeTableItem {
                source: "ACAD_TABLE",
                layer: "A-SCHED".to_string(),
                table_title: Some("FASTENER SCHEDULE".to_string()),
                bbox: [100.0, 100.0, 200.0, 200.0],
                row_count: 3,
                col_count: 2,
                cell_count: 6,
                rows: vec![
                    "ITEM | SPEC".to_string(),
                    "B1 | M10 HEX".to_string(),
                    "B2 | M10 SOCKET".to_string(),
                ],
                grid: Vec::new(),
                cells: Vec::new(),
                handle: Some("3C".to_string()),
                space: Some("Model".to_string()),
            }],
            grid_tables: vec![GridTableItem {
                source: "line_grid",
                table_title: Some("PIPE SCHEDULE".to_string()),
                bbox: [220.0, 100.0, 320.0, 200.0],
                row_count: 2,
                col_count: 2,
                cell_count: 4,
                rows: vec!["P1 | M10 FLANGE".to_string(), "P2 | M10 GASKET".to_string()],
                grid: Vec::new(),
                cells: Vec::new(),
                handle: Some("4D".to_string()),
                space: Some("Model".to_string()),
                angle_deg: None,
            }],
            grid_tables_total: 1,
            grid_tables_truncated: false,
            grid_tables_skipped_reason: None,
            design_notes: vec![DesignNoteBlock {
                header: "NOTES".to_string(),
                bbox: [350.0, 100.0, 450.0, 200.0],
                line_count: 2,
                lines: vec![
                    "1. Use M10 stainless fasteners.".to_string(),
                    "2. Torque M10 bolts to 45 Nm.".to_string(),
                ],
                text: String::new(),
                space: Some("Model".to_string()),
            }],
            title_block: None,
            xrefs: Vec::new(),
            has_3d: BTreeMap::new(),
            needs_oda_fallback: false,
            oda_fallback_reason: None,
            degraded: false,
            degraded_reasons: Vec::new(),
            calibrated_scale: None,
            warning_counts: BTreeMap::new(),
            warning_samples: BTreeMap::new(),
            entity_rows: Vec::new(),
            geodata: None,
            diagonal_headers: Vec::new(),
            stitched_tables: Vec::new(),
            ole_tables: Vec::new(),
            xref_status: Vec::new(),
            missing_shx_fonts: Vec::new(),
            unit_mismatch_warning: None,
            depth_truncated_count: 0,
            cycle_refs_count: 0,
            stitched_tokens_total: 0,
            dynamic_fields: Vec::new(),
            layout_rot_rad: 0.0,
            layout_canon_bbox: None,
            layout_canon_grid_bboxes: Vec::new(),
            layout_canon_note_bboxes: Vec::new(),
            layout_canon_tb_bbox: None,
        };

        let full = search_inspect_output(&out, "M10", false, 100).unwrap();
        // 1 TEXT + 1 DIM + 2 NATIVE_TABLE rows + 2 GRID_TABLE rows + 2 DESIGN_NOTE lines = 8
        assert_eq!(full.hit_count, 8);
        assert_eq!(full.returned_hits, 8);
        assert!(!full.truncated);
        assert_eq!(full.hits[0].handle.as_deref(), Some("1A"));
        assert_eq!(full.hits[1].handle.as_deref(), Some("2B"));
        assert_eq!(full.hits[2].handle.as_deref(), Some("3C"));
        assert_eq!(full.hits[4].handle.as_deref(), Some("4D"));

        let capped = search_inspect_output(&out, "M10", false, 3).unwrap();
        assert_eq!(capped.hit_count, 8);
        assert_eq!(capped.returned_hits, 3);
        assert!(capped.truncated);
        assert_eq!(capped.hits.len(), 3);
    }

    #[test]
    fn test_sparse_sheet_and_outer_border_grid_table_filtering() {
        use acadrust::entities::Line;

        // 1. Sparse sheet: clipped smart_bbox matches only the corner title block while raw lines span 841x594
        let mut doc = CadDocument::new();
        // Outer sheet border [0..841, 0..594]
        for (x0, y0, x1, y1) in [
            (0.0, 0.0, 841.0, 0.0),
            (841.0, 0.0, 841.0, 594.0),
            (841.0, 594.0, 0.0, 594.0),
            (0.0, 594.0, 0.0, 0.0),
        ] {
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
                .unwrap();
        }
        // Dense title block in bottom-right [720..841, 0..210] (3 cols x 4 rows)
        for &y in &[0.0, 50.0, 100.0, 150.0, 210.0] {
            doc.add_entity(EntityType::Line(Line::from_coords(720.0, y, 0.0, 841.0, y, 0.0)))
                .unwrap();
        }
        for &x in &[720.0, 760.0, 800.0, 841.0] {
            doc.add_entity(EntityType::Line(Line::from_coords(x, 0.0, 0.0, x, 210.0, 0.0)))
                .unwrap();
        }
        let texts = vec![
            TextItem {
                x: 740.0,
                y: 180.0,
                cx: 740.0,
                cy: 180.0,
                text: "NO.".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
            TextItem {
                x: 780.0,
                y: 180.0,
                cx: 780.0,
                cy: 180.0,
                text: "TITLE".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
            TextItem {
                x: 820.0,
                y: 180.0,
                cx: 820.0,
                cy: 180.0,
                text: "DATE".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
            TextItem {
                x: 740.0,
                y: 125.0,
                cx: 740.0,
                cy: 125.0,
                text: "DWG NO".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
            TextItem {
                x: 780.0,
                y: 125.0,
                cx: 780.0,
                cy: 125.0,
                text: "ISO-01".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
            TextItem {
                x: 740.0,
                y: 25.0,
                cx: 740.0,
                cy: 25.0,
                text: "SCALE".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
            TextItem {
                x: 780.0,
                y: 25.0,
                cx: 780.0,
                cy: 25.0,
                text: "1:100".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
        ];

        let layer_states = build_layer_states(&doc);
        let (_, _, ents, _) = resolve_active_layout(&doc, "Model", &layer_states).unwrap();
        // Simulate compute_smart_bbox_rs clipping to the title block region [720..841, 0..210]
        let clipped_smart_bbox = BBoxDict::from_bounds(720.0, 0.0, 841.0, 210.0);
        let (tables, _, _, _) = extract_grid_tables_rs(
            &doc,
            &ents,
            &layer_states,
            &texts,
            &[],
            Some(&clipped_smart_bbox),
            false,
            1.0,
            0.0,
        );
        assert_eq!(tables.len(), 1, "clipped sparse-sheet title block must NOT be discarded");
        assert!(tables[0].bbox[0] >= 719.0 && tables[0].bbox[2] <= 842.0);
        assert!(tables[0].bbox[3] <= 211.0, "outer sheet border must still be stripped");

        let tb = extract_title_block_rs(&texts, &tables, Some(&clipped_smart_bbox))
            .expect("title block extracted even when smart_bbox clipped to title block");
        assert_eq!(tb.drawing_no.as_deref(), Some("ISO-01"));
        assert_eq!(tb.scale.as_deref(), Some("1:100"));

        // 2. Standalone schedule spanning 100% of sheet with NO outer border must be kept
        let mut solo_doc = CadDocument::new();
        for &y in &[0.0, 25.0, 50.0, 75.0, 100.0] {
            solo_doc
                .add_entity(EntityType::Line(Line::from_coords(0.0, y, 0.0, 300.0, y, 0.0)))
                .unwrap();
        }
        for &x in &[0.0, 100.0, 200.0, 300.0] {
            solo_doc
                .add_entity(EntityType::Line(Line::from_coords(x, 0.0, 0.0, x, 100.0, 0.0)))
                .unwrap();
        }
        let solo_texts = vec![
            TextItem {
                x: 50.0,
                y: 88.0,
                cx: 50.0,
                cy: 88.0,
                text: "ITEM".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
            TextItem {
                x: 150.0,
                y: 88.0,
                cx: 150.0,
                cy: 88.0,
                text: "SPEC".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
            TextItem {
                x: 50.0,
                y: 62.0,
                cx: 50.0,
                cy: 62.0,
                text: "P1".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
            TextItem {
                x: 150.0,
                y: 62.0,
                cx: 150.0,
                cy: 62.0,
                text: "DN100".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
            TextItem {
                x: 50.0,
                y: 37.0,
                cx: 50.0,
                cy: 37.0,
                text: "P2".to_string(),
                etype: "TEXT".to_string(),
                layer: "0".to_string(),
                aci: 7,
                height: 3.0,
                handle: None,
            },
        ];
        let solo_ls = build_layer_states(&solo_doc);
        let (_, _, solo_ents, _) = resolve_active_layout(&solo_doc, "Model", &solo_ls).unwrap();
        let solo_bb = BBoxDict::from_bounds(0.0, 0.0, 300.0, 100.0);
        let (solo_tables, _, _, _) = extract_grid_tables_rs(
            &solo_doc,
            &solo_ents,
            &solo_ls,
            &solo_texts,
            &[],
            Some(&solo_bb),
            false,
            1.0,
            0.0,
        );
        assert_eq!(solo_tables.len(), 1, "standalone 100%-sheet schedule must be kept");
    }

    #[test]
    fn test_doc_cache_byte_budget_lru_eviction() {
        let make_entry = |name: &str, est_bytes: usize| -> DocCacheEntry {
            let probe = ProbeInfo {
                version_code: None,
                tianzheng_suspected: false,
                tianzheng_markers: Vec::new(),
                file_size_bytes: 100,
                skipped_records: 0,
                recovered_errors: 0,
                unknown_entities: 0,
                extended_entities: 0,
                diag_count: 0,
                invalid_entities: 0,
                invalid_entity_samples: Vec::new(),
            };
            DocCacheEntry {
                canon_path: name.to_string(),
                raw_path: name.to_string(),
                size: 100,
                mtime_ns: 1,
                fingerprint: 1,
                est_bytes,
                cached: Arc::new(CachedCadDoc {
                    doc: Arc::new(CadDocument::new()),
                    probe,
                }),
            }
        };

        let budget = 100;
        let mut cache = DocLruCache::new();
        assert!(cache.insert_with_budget(make_entry("a", 40), budget).is_empty());
        assert!(cache.insert_with_budget(make_entry("b", 40), budget).is_empty());
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.total_bytes(), 80);

        // Inserting 40 bytes exceeds 100-byte budget -> evicts oldest ("a")
        let evicted = cache.insert_with_budget(make_entry("c", 40), budget);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].canon_path, "a");
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.total_bytes(), 80);

        // Single mega entry exceeding budget (150 > 100) evicts all older entries but stays active
        let evicted_mega = cache.insert_with_budget(make_entry("mega", 150), budget);
        assert_eq!(evicted_mega.len(), 2);
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.entries[0].canon_path, "mega");

        // Zero budget disables caching and drains existing entry
        let evicted_zero = cache.insert_with_budget(make_entry("z", 10), 0);
        assert_eq!(evicted_zero.len(), 1);
        assert_eq!(evicted_zero[0].canon_path, "mega");
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn test_generic_callout_clusters_tight_stack_leader_bar_and_exclusions() {
        let mk = |x: f64, y: f64, cx: f64, cy: f64, h: f64, etype: &str, layer: &str, text: &str| TextItem {
            x,
            y,
            cx,
            cy,
            text: text.to_string(),
            etype: etype.to_string(),
            layer: layer.to_string(),
            aci: 7,
            height: h,
            handle: None,
        };
        let texts = vec![
            // 1. Direct tight stack (dy = 1.58 * h) across two layers
            mk(100.0, 200.0, 110.0, 201.25, 2.5, "TEXT", "0", "7#Unit"),
            mk(100.3, 196.05, 110.0, 197.30, 2.5, "TEXT", "ANNO", "(630KVA)"),
            // 2. Leader-bar stack (dy = 2.68 * h) with MULTILEADER + TEXT
            mk(400.0, 200.0, 385.0, 200.0, 10.0, "MULTILEADER", "0", "10#Unit"),
            mk(365.0, 173.2, 385.0, 173.2, 10.0, "TEXT", "ANNO", "1000kVA"),
            // 3. Unbarred wide legend pair (dy = 2.25 * h) -> must NOT merge
            mk(700.0, 200.0, 720.0, 200.0, 10.0, "TEXT", "LEGEND", "Legend Item A"),
            mk(700.0, 177.5, 720.0, 177.5, 10.0, "TEXT", "LEGEND", "Legend Item B"),
            // 4. Long vertical unbarred list (5 rows at dy = 1.4 * h) -> must NOT merge
            mk(900.0, 200.0, 910.0, 200.0, 5.0, "TEXT", "LIST", "Row 01"),
            mk(900.0, 193.0, 910.0, 193.0, 5.0, "TEXT", "LIST", "Row 02"),
            mk(900.0, 186.0, 910.0, 186.0, 5.0, "TEXT", "LIST", "Row 03"),
            mk(900.0, 179.0, 910.0, 179.0, 5.0, "TEXT", "LIST", "Row 04"),
            mk(900.0, 172.0, 910.0, 172.0, 5.0, "TEXT", "LIST", "Row 05"),
            // 5. Inside excluded table bbox -> must NOT merge
            mk(10.0, 20.0, 20.0, 20.0, 3.0, "TEXT", "TBL", "Cell Top"),
            mk(10.0, 15.5, 20.0, 15.5, 3.0, "TEXT", "TBL", "Cell Bot"),
        ];
        let tables = vec![NativeTableItem {
            source: "ACAD_TABLE",
            layer: "TBL".to_string(),
            table_title: None,
            bbox: [0.0, 0.0, 60.0, 40.0],
            row_count: 2,
            col_count: 1,
            cell_count: 2,
            rows: vec!["Cell Top".to_string(), "Cell Bot".to_string()],
            grid: vec![],
            cells: vec![],
            handle: None,
            space: None,
        }];
        let clusters = extract_callout_clusters_from_parts(&texts, &[], &tables, &[], None, &[]);
        assert_eq!(clusters.len(), 2, "expected exactly 2 valid callout clusters, got {:?}", clusters.iter().map(|c| &c.text).collect::<Vec<_>>());
        assert!(clusters.iter().any(|c| c.text == "7#Unit (630KVA)" && !c.has_leader_bar && c.layers.len() == 2));
        assert!(clusters.iter().any(|c| c.text == "10#Unit 1000kVA" && c.has_leader_bar));
    }

    #[test]
    fn test_gb_title_block_rejects_sheet_count_and_detects_unit_mismatch() {
        let w = detect_unit_mismatch_from_texts(
            4,
            ["说明：1、图中高程以m计，其余尺寸均以cm计。"],
        )
        .expect("should detect cm vs mm mismatch");
        assert_eq!(w.header_insunits, 4);
        assert_eq!(w.declared_unit, "centimeters");
        assert!((w.area_ratio_vs_header - 100.0).abs() < 1e-6);
        assert!(detect_unit_mismatch_from_texts(5, ["图中尺寸均以cm计"]).is_none());

        // Unlabeled title block must return drawing_title = None while exposing complete 2D grid
        let gt = GridTableItem {
            source: "line_grid",
            bbox: [200.0, 0.0, 420.0, 60.0],
            table_title: None,
            row_count: 3,
            col_count: 3,
            cell_count: 9,
            rows: vec![
                "制图  |  张三  |  低速轴".to_string(),
                "比例  |  1:1  |  45钢".to_string(),
                "日期  |  2024.05  |  共   张     第   张".to_string(),
            ],
            grid: vec![
                vec!["制图".into(), "张三".into(), "低速轴".into()],
                vec!["比例".into(), "1:1".into(), "45钢".into()],
                vec!["日期".into(), "2024.05".into(), "共   张     第   张".into()],
            ],
            cells: vec![],
            handle: None,
            space: None,
            angle_deg: None,
        };
        let bb = BBoxDict::from_bounds(0.0, 0.0, 420.0, 297.0);
        let tb = extract_title_block_rs(&[], &[gt], Some(&bb)).expect("title block");
        assert!(tb.drawing_title.is_none(), "unlabeled cell must not guess drawing_title: {:?}", tb.drawing_title);
        assert_eq!(tb.grid.len(), 3);
        assert_eq!(tb.grid[0][2], "低速轴");

        // Adversarial Case 1: English 2-row unlabeled title block -> drawing_title == None + grid retained
        let en_unlabeled = GridTableItem {
            source: "line_grid",
            bbox: [600.0, 0.0, 840.0, 80.0],
            table_title: None,
            row_count: 2,
            col_count: 2,
            cell_count: 4,
            rows: vec![
                "ACME HYDROPOWER STATION  |  REV A".to_string(),
                "GENERAL ARRANGEMENT PLAN  |  SHEET 1 OF 2".to_string(),
            ],
            grid: vec![
                vec!["ACME HYDROPOWER STATION".into(), "REV A".into()],
                vec!["GENERAL ARRANGEMENT PLAN".into(), "SHEET 1 OF 2".into()],
            ],
            cells: vec![],
            handle: None,
            space: None,
            angle_deg: None,
        };
        let bb2 = BBoxDict::from_bounds(0.0, 0.0, 840.0, 594.0);
        let tb2 = extract_title_block_rs(&[], &[en_unlabeled], Some(&bb2)).expect("english unlabeled");
        assert!(tb2.drawing_title.is_none());
        assert_eq!(tb2.grid.len(), 2);
        assert_eq!(tb2.grid[1][0], "GENERAL ARRANGEMENT PLAN");
    }

    #[test]
    fn test_rotated_35deg_sparse_frame_not_clipped_by_smart_bbox() {
        use acadrust::entities::{Line, Text};
        use acadrust::types::Vector3;
        let mut doc = CadDocument::new();
        let theta = 35.0_f64.to_radians();
        let (ct, st) = (theta.cos(), theta.sin());
        let rot = |x: f64, y: f64| -> (f64, f64) { (x * ct - y * st, x * st + y * ct) };

        // Wide title-block sheet [0..1000, 0..700] with geometry dense only on right edge [780..980]
        // rotated 35 deg and evaluated with auto_rotate=false (--no-rotate)
        let corners = [rot(0.0, 0.0), rot(1000.0, 0.0), rot(1000.0, 700.0), rot(0.0, 700.0)];
        for i in 0..4 {
            let a = corners[i];
            let b = corners[(i + 1) % 4];
            doc.add_entity(EntityType::Line(Line::from_coords(a.0, a.1, 0.0, b.0, b.1, 0.0)))
                .unwrap();
        }
        // 15 dense cells at right bottom corner
        for k in 0..15 {
            let (x0, y0) = rot(800.0, (k as f64) * 12.0);
            let (x1, y1) = rot(980.0, (k as f64) * 12.0);
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
                .unwrap();
            let (tx, ty) = rot(820.0, (k as f64) * 12.0 + 3.0);
            doc.add_entity(EntityType::Text(
                Text::with_value(format!("ROW-{k}"), Vector3::new(tx, ty, 0.0)).with_height(4.0),
            ))
            .unwrap();
        }

        let probe = ProbeInfo::default();
        let out = inspect_doc_rs("rotated_tb_35.dxf", &doc, probe, "Model", false).expect("inspect");
        let bb = out.bbox.expect("bbox");
        let exp_xmin = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let exp_xmax = corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let exp_ymin = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let exp_ymax = corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        assert!(
            bb.xmin <= exp_xmin + 1.0 && bb.xmax >= exp_xmax - 1.0 && bb.ymin <= exp_ymin + 1.0 && bb.ymax >= exp_ymax - 1.0,
            "rotated 35deg border was clipped! got={bb:?} expected=[{exp_xmin}, {exp_ymin}, {exp_xmax}, {exp_ymax}]"
        );
    }

    #[test]
    fn test_collinear_elevation_stitching_and_row_column_gap_split() {
        let mk = |x: f64, y: f64, h: f64, layer: &str, text: &str| TextItem {
            x,
            y,
            cx: x,
            cy: y,
            text: text.to_string(),
            etype: "TEXT".to_string(),
            layer: layer.to_string(),
            aci: 7,
            height: h,
            handle: None,
        };
        // Horizontal fragmented elevation '421.00' + 45-degree rotated '784.000'
        let mut texts = vec![
            mk(100.0, 50.0, 2.5, "ELEV", "4"),
            mk(102.0, 50.0, 2.5, "ELEV", "2"),
            mk(104.0, 50.0, 2.5, "ELEV", "1"),
            mk(105.8, 50.0, 2.5, "ELEV", "."),
            mk(107.6, 50.0, 2.5, "ELEV", "0"),
            mk(109.6, 50.0, 2.5, "ELEV", "0"),
        ];
        let step = 2.0 * std::f64::consts::FRAC_1_SQRT_2;
        for (idx, ch) in ["7", "8", "4", ".", "0", "0", "0"].iter().enumerate() {
            let d = idx as f64 * step;
            texts.push(mk(300.0 + d, 200.0 + d, 2.5, "ELEV_ROT", ch));
        }
        stitch_collinear_numeric_tokens(&mut texts);
        assert!(texts.iter().any(|t| t.text == "421.00"), "missing 421.00 in {:?}", texts.iter().map(|t| &t.text).collect::<Vec<_>>());
        assert!(texts.iter().any(|t| t.text == "784.000"), "missing 784.000 in {:?}", texts.iter().map(|t| &t.text).collect::<Vec<_>>());

        // Horizontal column-gap split in build_text_rows_rs (same Y, 200 units apart at height 2.5 -> gap 200 > col_break_gap)
        let row_items = vec![
            mk(10.0, 100.0, 2.5, "0", "LeftCol"),
            mk(250.0, 100.0, 2.5, "0", "RightCol"),
        ];
        let rows = build_text_rows_rs(&row_items);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].line, "LeftCol");
        assert_eq!(rows[1].line, "RightCol");
    }

    #[test]
    fn test_tarch_dxf_probe_and_conservation_identities_a_b_c() {
        let tmp_dir = std::env::temp_dir().join(format!("cadpeek_conserve_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);

        // 1. Minimal DXF containing a TCH_WALL unknown entity -> probe must flag tianzheng_suspected
        let tarch_dxf_path = tmp_dir.join("tarch_probe.dxf");
        let tarch_dxf = "\
0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n11\n100.0\n21\n0.0\n\
0\nTCH_WALL\n8\nWALL\n10\n0.0\n20\n0.0\n11\n100.0\n21\n100.0\n\
0\nENDSEC\n0\nEOF\n";
        std::fs::write(&tarch_dxf_path, tarch_dxf).unwrap();
        let (_tz_doc, tz_probe) = load_cad_doc(&tarch_dxf_path).expect("load tarch dxf");
        assert!(
            tz_probe.tianzheng_suspected || tz_probe.skipped_records >= 1,
            "TCH_WALL must be flagged or counted: {:?}",
            (tz_probe.tianzheng_suspected, tz_probe.unknown_entities, tz_probe.skipped_records)
        );

        // 2. Multi-block + overlapping nested polyline DXF for Conservation Identities A, B, C:
        // - Outer closed LWPOLYLINE [0..100, 0..80] (area = 8000)
        // - Inner nested LWPOLYLINE [20..40, 20..40] (area = 400): NonZero union deduplicates overlap -> 8000 (not 8400!)
        // - INSERT of UNIT_SQ ([0..10, 0..10], area=100) scaled (sx=2, sy=3) at (120, 10) -> [120..140, 10..40] (net area = 600)
        // Total union/net area across all pipelines = 8600.0; exact bbox = [0, 0, 140, 80]
        let cons_dxf_path = tmp_dir.join("conserve_multi.dxf");
        let cons_dxf = "\
0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n8\n0\n2\nUNIT_SQ\n70\n0\n10\n0.0\n20\n0.0\n\
0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n10\n0.0\n20\n0.0\n10\n10.0\n20\n0.0\n10\n10.0\n20\n10.0\n10\n0.0\n20\n10.0\n\
0\nENDBLK\n\
0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n10\n0.0\n20\n0.0\n10\n100.0\n20\n0.0\n10\n100.0\n20\n80.0\n10\n0.0\n20\n80.0\n\
0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n10\n20.0\n20\n20.0\n10\n20.0\n20\n40.0\n10\n40.0\n20\n40.0\n10\n40.0\n20\n20.0\n\
0\nINSERT\n8\n0\n2\nUNIT_SQ\n10\n120.0\n20\n10.0\n41\n2.0\n42\n3.0\n\
0\nENDSEC\n0\nEOF\n";
        std::fs::write(&cons_dxf_path, cons_dxf).unwrap();
        let cons_str = cons_dxf_path.to_str().unwrap();

        let (cons_doc, cons_probe) = load_cad_doc(&cons_dxf_path).expect("load cons_dxf");
        let ins = inspect_doc_rs(cons_str, &cons_doc, cons_probe, "Model", false)
            .expect("inspect_doc_rs");
        let ib = ins.bbox.as_ref().expect("inspect bbox");

        let jpg_out = tmp_dir.join("out.jpg");
        let pdf_out = tmp_dir.join("out.pdf");
        let ren = crate::render::render_file_impl(
            cons_str,
            jpg_out.to_str().unwrap(),
            "Model",
            false,
            "light",
            None,
            400,
            100,
            None,
        )
        .expect("render_file_impl");
        let pdf = crate::pdf_export::export_pdf_impl(
            cons_str,
            pdf_out.to_str().unwrap(),
            "Model",
            false,
            "light",
            None,
            None,
            None,
            false,
        )
        .expect("export_pdf_impl");

        // Identity A: inspect.bbox == render.bbox == pdf.bbox
        let ib_arr = [ib.xmin, ib.ymin, ib.xmax, ib.ymax];
        for i in 0..4 {
            assert!((ib_arr[i] - ren.bbox[i]).abs() <= 1e-3, "render bbox mismatch at {i}: {:?} vs {:?}", ib_arr, ren.bbox);
            assert!((ib_arr[i] - pdf.pages[0].bbox[i]).abs() <= 1e-3, "pdf bbox mismatch at {i}: {:?} vs {:?}", ib_arr, pdf.pages[0].bbox);
        }

        // Identity B: query with exact bbox returns all flattened polylines
        let q = crate::scene_ir::query_scene_entities_rs(cons_str, "Model", Some(ib_arr), &[], &[], None, false, 100)
            .expect("query_scene_entities_rs");
        assert_eq!(q.total, 3, "expected 3 expanded polylines in full bbox");

        // Identity C (v11 D2 Even-Odd hole subtraction):
        // Outer [0..100,0..80] (8000) minus inner hole [20..40,20..40] (400) + external [120..140,10..40] (600)
        // => net = 8200.0, gross = 8600.0 across all 3 pipelines (measure == loops == audit)
        let st = stats_impl(cons_str, "Model", false, None, None).expect("stats_impl");
        let lp = crate::scene_ir::extract_closed_loops_rs_opts(cons_str, "Model", false, &[], None, 0.0, false, 100)
            .expect("extract_closed_loops_rs_opts");
        let aud = crate::topology::audit_doc_filtered(&cons_doc, "Model", false, None, None, &[])
            .expect("audit_doc_filtered");
        assert!((st.total_closed_area - 8200.0).abs() < 1e-3, "stats area={}", st.total_closed_area);
        assert!((st.total_net_area - 8200.0).abs() < 1e-3, "stats net_area={}", st.total_net_area);
        assert!((st.total_gross_area - 8600.0).abs() < 1e-3, "stats gross_area={}", st.total_gross_area);
        assert!((lp.total_net_area - 8200.0).abs() < 1e-3, "loops net_area={}", lp.total_net_area);
        assert!((lp.total_gross_area - 8600.0).abs() < 1e-3, "loops gross_area={}", lp.total_gross_area);
        assert!((aud.total_net_area_cad - 8200.0).abs() < 1e-3, "audit net_area={}", aud.total_net_area_cad);
        assert!((aud.total_gross_area_cad - 8600.0).abs() < 1e-3, "audit gross_area={}", aud.total_gross_area_cad);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_dim_anchors_dimlfac_and_bound_targets() {
        use acadrust::entities::{Dimension, DimensionLinear, Line, LwPolyline, LwVertex};
        use acadrust::tables::DimStyle;
        use acadrust::types::Vector3;
        use acadrust::xdata::{ExtendedDataRecord, XDataValue};

        let mut doc = CadDocument::new();
        let mut ds = DimStyle::new("MY_5X".to_string());
        ds.dimlfac = 5.0;
        let _ = doc.dim_styles.add(ds);

        // Two distinct boundary layers measured at defpoint1=(100,200) and defpoint2=(945,200)
        let mut poly_outer = LwPolyline::new();
        poly_outer.common.layer = "EXCAV_OUTER".to_string();
        poly_outer.vertices = vec![
            LwVertex::from_coords(100.0, 0.0),
            LwVertex::from_coords(100.0, 400.0),
        ];
        let outer_h = doc.add_entity(EntityType::LwPolyline(poly_outer)).unwrap();

        let mut line_center = Line::from_coords(945.0, 0.0, 0.0, 945.0, 400.0, 0.0);
        line_center.common.layer = "CENTERLINE".to_string();
        let center_h = doc.add_entity(EntityType::Line(line_center)).unwrap();

        let mut dim = DimensionLinear::horizontal(
            Vector3::new(100.0, 200.0, 0.0),
            Vector3::new(945.0, 200.0, 0.0),
        );
        dim.definition_point = Vector3::new(945.0, 260.0, 0.0);
        dim.base.text_middle_point = Vector3::new(522.5, 270.0, 0.0);
        dim.base.style_name = "MY_5X".to_string();
        // Also verify XDATA DSTYLE 144 per-entity override takes precedence over DimStyle
        let mut rec = ExtendedDataRecord::new("ACAD");
        rec.add_value(XDataValue::String("DSTYLE".to_string()));
        rec.add_value(XDataValue::ControlString("{".to_string()));
        rec.add_value(XDataValue::Integer16(144));
        rec.add_value(XDataValue::Real(2.5));
        rec.add_value(XDataValue::ControlString("}".to_string()));
        dim.base.common.extended_data.add_record(rec);
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim)))).unwrap();

        let probe = ProbeInfo::default();
        let out = inspect_doc_rs("synthetic_dims.dxf", &doc, probe, "Model", false).expect("inspect");
        assert_eq!(out.dims.len(), 1);
        let d = &out.dims[0];
        assert_eq!(d.dim_type.as_deref(), Some("linear"));
        assert_eq!(d.defpoint1, Some([100.0, 200.0]));
        assert_eq!(d.defpoint2, Some([945.0, 200.0]));
        assert_eq!(d.dim_line_point, Some([945.0, 260.0]));
        assert_eq!(d.direction, Some([1.0, 0.0]));
        assert_eq!(d.angle_deg, Some(0.0));
        assert_eq!(d.dimlfac, Some(2.5));
        let outer_hex = format!("{:X}", outer_h.value());
        let center_hex = format!("{:X}", center_h.value());
        assert!(
            d.bound_targets.iter().any(|t| t.anchor == "defpoint1" && t.handle == outer_hex && t.layer == "EXCAV_OUTER"),
            "missing defpoint1 target: {:?}",
            d.bound_targets.iter().map(|t| (&t.handle, &t.layer, t.anchor, t.match_kind)).collect::<Vec<_>>()
        );
        assert!(
            d.bound_targets.iter().any(|t| t.anchor == "defpoint2" && t.handle == center_hex && t.layer == "CENTERLINE"),
            "missing defpoint2 target: {:?}",
            d.bound_targets.iter().map(|t| (&t.handle, &t.layer, t.anchor, t.match_kind)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_dynamic_block_name_recovery_acad_field_and_rotated_grid_table() {
        use acadrust::entities::{Insert, Line, Text};
        use acadrust::objects::{Dictionary, Field, XRecord};
        use acadrust::tables::BlockRecord;
        use acadrust::types::Vector3;
        use acadrust::DxfWriter;

        let mut doc = CadDocument::new();

        // 1. Dynamic block definition "Door_Single" referenced by anonymous block "*U12" via
        // INSERT's extension dictionary -> AcDbBlockRepresentation -> block_representations
        let mut dyn_def = BlockRecord::new("Door_Single");
        let dyn_def_h = doc.allocate_handle();
        dyn_def.handle = dyn_def_h;
        doc.block_records.add(dyn_def).unwrap();

        let mut anon_br = BlockRecord::new("*U12");
        let anon_h = doc.allocate_handle();
        anon_br.handle = anon_h;
        doc.block_records.add(anon_br).unwrap();
        let door_line = Line::from_coords(0.0, 0.0, 0.0, 900.0, 0.0, 0.0);
        let dl_h = doc.add_entity(EntityType::Line(door_line)).unwrap();
        doc.block_records
            .get_mut("*U12")
            .unwrap()
            .entity_handles
            .push(dl_h);

        let mut ins = Insert::new("*U12", Vector3::new(1000.0, 1000.0, 0.0));
        let xdict_h = doc.allocate_handle();
        let rep_h = doc.allocate_handle();
        ins.common.xdictionary_handle = Some(xdict_h);
        let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();

        let mut xdict = Dictionary::default();
        xdict.handle = xdict_h;
        xdict.owner = ins_h;
        xdict.entries.push(("AcDbBlockRepresentation".to_string(), rep_h));
        doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));

        let mut xrec = XRecord::default();
        xrec.handle = rep_h;
        xrec.owner = xdict_h;
        doc.objects.insert(rep_h, ObjectType::XRecord(xrec));
        doc.block_representations.insert(rep_h, dyn_def_h);

        // 2. ACAD_FIELD object in doc.objects
        let mut fld = Field::default();
        fld.handle = doc.allocate_handle();
        fld.code = "%<\\AcObjProp Object(%<\\_ObjId 42>%).Area>%".to_string();
        fld.evaluator_id = "AcObjProp".to_string();
        fld.format = "%lu2%pr2".to_string();
        fld.value_string = "36.50".to_string();
        fld.referenced_objects.push(dyn_def_h);
        doc.objects.insert(fld.handle, ObjectType::Field(fld));

        // Verify direct dynamic-block name recovery + field extraction on in-memory CadDocument
        let scene = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).unwrap();
        assert_eq!(scene.block_instances.len(), 1);
        assert_eq!(scene.block_instances[0].block_name, "Door_Single");
        assert_eq!(scene.block_instances[0].raw_block_name, "*U12");
        assert!(scene.block_instances[0].is_dynamic_block);
        let insts = crate::scene_ir::list_block_instances_in_scene(&scene, Some("*U12"), None, None, 0);
        assert_eq!(insts.instances.len(), 1);
        assert_eq!(insts.instances[0].block_name, "Door_Single");
        let fields = collect_dynamic_fields_rs(&doc);
        assert!(
            fields
                .iter()
                .any(|f| f.value == "36.50" && f.evaluator_id == "AcObjProp" && f.referenced_handles.len() == 1),
            "missing dynamic_fields: {:?}",
            fields
        );

        // 3. 2x2 grid table rotated by 22.5 degrees (no orthogonal segments at 0 deg) via DXF roundtrip
        let theta = 22.5_f64.to_radians();
        let (ct, st) = (theta.cos(), theta.sin());
        let rot_pt = |lx: f64, ly: f64| -> (f64, f64) {
            (5000.0 + lx * ct - ly * st, 2000.0 + lx * st + ly * ct)
        };
        for y in [0.0_f64, 50.0, 100.0] {
            let (x0, y0) = rot_pt(0.0, y);
            let (x1, y1) = rot_pt(200.0, y);
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
                .unwrap();
        }
        for x in [0.0_f64, 100.0, 200.0] {
            let (x0, y0) = rot_pt(x, 0.0);
            let (x1, y1) = rot_pt(x, 100.0);
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
                .unwrap();
        }
        for (txt, lx, ly) in [
            ("ITEM", 50.0, 75.0),
            ("QTY", 150.0, 75.0),
            ("BOLT", 50.0, 25.0),
            ("24", 150.0, 25.0),
        ] {
            let (tx, ty) = rot_pt(lx, ly);
            doc.add_entity(EntityType::Text(
                Text::with_value(txt.to_string(), Vector3::new(tx, ty, 0.0)).with_height(8.0),
            ))
            .unwrap();
        }

        let dir = std::env::temp_dir().join(format!("cadpeek_v10_s3_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("dyn_field_rot.dxf");
        DxfWriter::new(&doc).write_to_file(&p).unwrap();

        let out = inspect_impl(p.to_str().unwrap(), "Model", false).expect("inspect");
        assert!(
            out.grid_tables
                .iter()
                .any(|t| t.row_count == 2
                    && t.col_count == 2
                    && t.rows.iter().any(|r| r.contains("BOLT") && r.contains("24"))
                    && t.angle_deg.is_some_and(|a| (a - 22.5).abs() < 0.5)),
            "missing 22.5-deg rotated grid_table: {:?}",
            out.grid_tables
                .iter()
                .map(|t| (&t.rows, t.angle_deg))
                .collect::<Vec<_>>()
        );

        let st_out = stats_impl(p.to_str().unwrap(), "Model", false, None, None).expect("stats");
        assert!(st_out.by_block.iter().any(|b| b.count == 1 && b.dynamic_count == 1));

        // Explicit --unit m & --scale 20 unit/scale differential test on 2m x 2m structure
        let dir2 = std::env::temp_dir().join(format!("cadpeek_v10_unit_scale_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir2);
        let up = dir2.join("small_2x2m.dxf");
        let mut udoc = CadDocument::new();
        udoc.header.insertion_units = 4; // header mistakenly left as mm
        let mut pl = acadrust::entities::LwPolyline::new();
        pl.is_closed = true;
        pl.vertices = vec![
            acadrust::entities::LwVertex::from_coords(0.0, 0.0),
            acadrust::entities::LwVertex::from_coords(2.0, 0.0),
            acadrust::entities::LwVertex::from_coords(2.0, 2.0),
            acadrust::entities::LwVertex::from_coords(0.0, 2.0),
        ];
        udoc.add_entity(EntityType::LwPolyline(pl)).unwrap();
        DxfWriter::new(&udoc).write_to_file(&up).unwrap();

        let auto_st = stats_impl_with_measure_opts(up.to_str().unwrap(), "Model", false, None, None, None, None).unwrap();
        let m_st = stats_impl_with_measure_opts(up.to_str().unwrap(), "Model", false, None, None, Some("m"), None).unwrap();
        let sc_st = stats_impl_with_measure_opts(up.to_str().unwrap(), "Model", false, None, None, Some("m"), Some(20.0)).unwrap();
        assert!((auto_st.total_net_area_m2.unwrap_or(0.0) - 0.0).abs() < 1e-6);
        assert!((m_st.total_net_area_m2.unwrap_or(0.0) - 4.0).abs() < 1e-3);
        assert!((sc_st.total_net_area - 1600.0).abs() < 1e-3);
        assert!((sc_st.total_net_area_m2.unwrap_or(0.0) - 1600.0).abs() < 1e-3);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn test_oracle_fixes_hatch_acis_nested_ocs_proxy_and_text_bbox() {
        use acadrust::entities::{
            BoundaryEdge, BoundaryPath, CircularArcEdge, EntityCommon, ExtendedEntity,
            ExtendedEntityData, Hatch, Insert, Line, LwPolyline, LwVertex, ProxyEntityData, Region,
            Solid3D, Text,
        };
        use acadrust::objects::ProxyPayload;
        use acadrust::tables::BlockRecord;
        use acadrust::types::{Vector2, Vector3};

        // 1. Partial circular arc HATCH with huge radius must NOT inflate to full circle
        let mut h = Hatch::new();
        let mut path = BoundaryPath::new();
        path.edges.push(BoundaryEdge::CircularArc(CircularArcEdge {
            center: Vector2::new(-50_000.0, 100.0),
            radius: 50_100.0,
            start_angle: -0.001,
            end_angle: 0.001,
            counter_clockwise: true,
        }));
        h.paths.push(path);
        let h_bb = entity_raw_bbox_2d(&EntityType::Hatch(Box::new(h))).expect("hatch bbox");
        assert!(
            h_bb.0 > 50.0 && h_bb.2 < 150.0 && h_bb.1 > 40.0 && h_bb.3 < 160.0,
            "partial circular arc hatch inflated to full circle: {h_bb:?}"
        );

        // 2. Empty-wire Solid3D & Region must return None (never (0,0,0,0) sentinel)
        assert!(entity_raw_bbox_2d(&EntityType::Solid3D(Solid3D::new())).is_none());
        assert!(entity_raw_bbox_2d(&EntityType::Region(Region::new())).is_none());

        // 3. Recursive compute_block_bboxes on nested INSERT + empty-wire REGION inside block
        let mut doc = CadDocument::new();
        let child_br = BlockRecord::new("CHILD_OFFSET");
        let _ = doc.block_records.add(child_br);
        let h_line = doc
            .add_entity(EntityType::Line(Line::from_coords(
                100_000.0, 500.0, 0.0, 100_050.0, 520.0, 0.0,
            )))
            .unwrap();
        let h_reg = doc.add_entity(EntityType::Region(Region::new())).unwrap();
        if let Some(br) = doc.block_records.get_mut("CHILD_OFFSET") {
            br.entity_handles.push(h_line);
            br.entity_handles.push(h_reg);
        }
        let mut parent_br = BlockRecord::new("PARENT_WRAP");
        parent_br.base_point = Vector3::ZERO;
        let _ = doc.block_records.add(parent_br);
        let nested_ins = Insert::new("CHILD_OFFSET", Vector3::new(-99_900.0, -400.0, 0.0));
        let h_ins = doc.add_entity(EntityType::Insert(nested_ins)).unwrap();
        if let Some(br) = doc.block_records.get_mut("PARENT_WRAP") {
            br.entity_handles.push(h_ins);
        }

        let ls = build_layer_states(&doc);
        let blk_bb = compute_block_bboxes(&doc, &ls);
        let pbb = blk_bb.get("PARENT_WRAP").copied().expect("parent block bbox");
        assert!(
            (pbb.0 - 100.0).abs() < 1e-3 && (pbb.2 - 150.0).abs() < 1e-3,
            "nested insert / empty region polluted block bbox: {pbb:?}"
        );

        // 4. 3D vertical LWPOLYLINE Arbitrary Axis OCS -> WCS
        let mut vpl = LwPolyline::new();
        vpl.normal = Vector3::new(-0.819686779574583, -0.5728119965491724, 0.0);
        vpl.elevation = -2_241_911.525783664;
        vpl.vertices = vec![
            LwVertex::from_coords(-2_313_954.130805902, 2132.0),
            LwVertex::from_coords(-2_314_022.830805901, 2132.0),
        ];
        let vbb = entity_raw_bbox_2d(&EntityType::LwPolyline(vpl)).expect("3d ocs lwpoly bbox");
        assert!(
            vbb.0 > 512_000.0 && vbb.2 < 512_300.0 && vbb.1 > 3_180_800.0 && vbb.3 < 3_181_100.0,
            "3D vertical LWPOLYLINE OCS->WCS wrong: {vbb:?}"
        );

        // 5. AcGi proxy text fallback + unextracted proxy warning + sheet_bbox/extents_bbox + TEXT non-zero bbox
        let dir = std::env::temp_dir().join(format!("cadpeek_oracle_fixes_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let mut tdoc = CadDocument::new();
        // Dense main cluster (10 lines in [100..200, 100..200]) + 1 tiny far outlier at (50000, 50000)
        for i in 0..10 {
            let y = 100.0 + (i as f64) * 10.0;
            tdoc.add_entity(EntityType::Line(Line::from_coords(
                100.0, y, 0.0, 200.0, y, 0.0,
            )))
            .unwrap();
        }
        tdoc.add_entity(EntityType::Line(Line::from_coords(
            50_000.0, 50_000.0, 0.0, 50_000.1, 50_000.1, 0.0,
        )))
        .unwrap();
        let mut tx = Text::new();
        tx.value = "Pump Station A1".to_string();
        tx.insertion_point = Vector3::new(110.0, 150.0, 0.0);
        tx.height = 5.0;
        tx.width_factor = 1.0;
        tdoc.add_entity(EntityType::Text(tx)).unwrap();

        // Build an AcGi UnicodeText (rec_type 36) proxy payload
        let mut stream = Vec::new();
        let mut rec = Vec::new();
        // pos (120, 160, 0)
        for v in [120.0_f64, 160.0, 0.0] {
            rec.extend_from_slice(&v.to_le_bytes());
        }
        // normal + direction (48 bytes)
        rec.extend_from_slice(&[0u8; 48]);
        // height at offset 72
        rec.extend_from_slice(&4.0_f64.to_le_bytes());
        // pad to offset 96 (16 bytes)
        rec.extend_from_slice(&[0u8; 16]);
        for u in "JTP1.6 Winch".encode_utf16() {
            rec.extend_from_slice(&u.to_le_bytes());
        }
        rec.extend_from_slice(&[0u8, 0u8]);
        while rec.len() % 4 != 0 {
            rec.push(0);
        }
        let rec_size = (8 + rec.len()) as u32;
        let total_size = 8 + rec_size;
        stream.extend_from_slice(&total_size.to_le_bytes());
        stream.extend_from_slice(&1u32.to_le_bytes());
        stream.extend_from_slice(&rec_size.to_le_bytes());
        stream.extend_from_slice(&36u32.to_le_bytes());
        stream.extend_from_slice(&rec);

        let proxy_good = EntityType::Extended(Box::new(ExtendedEntity {
            common: EntityCommon::new(),
            data: ExtendedEntityData::Proxy(ProxyEntityData {
                proxy_id: 498,
                class_id: 500,
                dxf_subclass: "AcDbMLeader".to_string(),
                version: 0,
                dwg_version: 21,
                maintenance_version: 0,
                from_dxf: false,
                graphics: ProxyPayload::from_bytes(&stream),
                payload: ProxyPayload::default(),
                text_payload: ProxyPayload::default(),
                object_ids: Vec::new(),
                dxf_data: Vec::new(),
            }),
        }));
        let proxy_empty = EntityType::Extended(Box::new(ExtendedEntity {
            common: EntityCommon::new(),
            data: ExtendedEntityData::Proxy(ProxyEntityData {
                proxy_id: 498,
                class_id: 501,
                dxf_subclass: "AcDbOpaqueCustom".to_string(),
                version: 0,
                dwg_version: 21,
                maintenance_version: 0,
                from_dxf: false,
                graphics: ProxyPayload::default(),
                payload: ProxyPayload::default(),
                text_payload: ProxyPayload::default(),
                object_ids: Vec::new(),
                dxf_data: Vec::new(),
            }),
        }));
        tdoc.add_entity(proxy_good).unwrap();
        tdoc.add_entity(proxy_empty).unwrap();

        let p_dwg = dir.join("oracle_fixes.dwg");
        acadrust::DwgWriter::write_to_file(&p_dwg, &tdoc).unwrap();

        let ins = inspect_impl(p_dwg.to_str().unwrap(), "Model", false).expect("inspect dwg");
        assert!(
            ins.texts.iter().any(|t| t.text.contains("JTP1.6 Winch")),
            "inspect missed AcGi proxy text: {:?}",
            ins.texts.iter().map(|t| &t.text).collect::<Vec<_>>()
        );
        assert_eq!(ins.warning_counts.get("ACAD_PROXY_FALLBACK").copied(), Some(1));
        assert_eq!(ins.warning_counts.get("ACAD_PROXY_UNEXTRACTED").copied(), Some(1));
        assert!(ins.needs_oda_fallback, "unextracted proxy must trigger needs_oda_fallback");
        assert_eq!(ins.bbox_outliers_excluded, 1);
        let sb = ins.sheet_bbox.as_ref().unwrap();
        let eb = ins.extents_bbox.as_ref().unwrap();
        assert!(sb.xmax < 300.0 && eb.xmax > 49_000.0, "sheet={sb:?}, extents={eb:?}");

        let q = scene_ir::query_scene_entities_rs(
            p_dwg.to_str().unwrap(),
            "Model",
            None,
            &[],
            &["ANY_TEXT".to_string()],
            None,
            false,
            100,
        )
        .expect("query ANY_TEXT");
        assert!(q.entities.iter().any(|e| e.text.as_deref() == Some("JTP1.6 Winch")));
        let pump = q
            .entities
            .iter()
            .find(|e| e.text.as_deref() == Some("Pump Station A1"))
            .expect("pump text in query");
        assert!(
            (pump.bbox[2] - pump.bbox[0]) > 10.0 && (pump.bbox[3] - pump.bbox[1]) >= 4.0,
            "TEXT bbox in query must have real width and height, got {:?}",
            pump.bbox
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase2_clip_missing_glyphs_bad_coords_cycles_and_preflight() {
        let dir = std::env::temp_dir().join(format!("cadpeek_phase2_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);

        // 2.1: Exact f64 Liang-Barsky clipping preserves slope 0.3 at far = 1e7
        let clipped = render::clip_segment_f64((0.0, 0.0), (1e7, 3e6), [-10.0, -10.0, 110.0, 110.0])
            .expect("clipped segment");
        let dx = clipped.1.0 - clipped.0.0;
        let dy = clipped.1.1 - clipped.0.1;
        assert!(dx > 100.0 && ((dy / dx) - 0.3).abs() < 1e-9, "clipped={clipped:?}");

        // 2.2: Missing-glyph report when rendering CJK text with Latin-only font
        let latin_font = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
        if Path::new(latin_font).is_file() {
            let cjk_dxf = dir.join("cjk_missing.dxf");
            let cjk_body = concat!(
                "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
                "0\nSECTION\n2\nENTITIES\n",
                "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n100\n21\n0\n31\n0\n",
                "0\nTEXT\n8\n0\n10\n10\n20\n10\n30\n0\n40\n5\n1\n总平面布置图\n",
                "0\nENDSEC\n0\nEOF\n",
            );
            fs::write(&cjk_dxf, cjk_body).unwrap();
            let jpg_p = dir.join("cjk_missing.jpg");
            let pdf_p = dir.join("cjk_missing.pdf");
            let ro = render::render_file_impl(
                cjk_dxf.to_str().unwrap(),
                jpg_p.to_str().unwrap(),
                "Model",
                false,
                "light",
                None,
                400,
                100,
                Some(latin_font),
            )
            .expect("render jpg");
            let mg_jpg = ro.missing_glyphs.expect("jpg must report missing CJK glyphs");
            assert_eq!(mg_jpg.count, 6);
            assert_eq!(mg_jpg.unique_chars, 6);

            let po = pdf_export::export_pdf_impl(
                cjk_dxf.to_str().unwrap(),
                pdf_p.to_str().unwrap(),
                "Model",
                false,
                "light",
                None,
                Some(latin_font),
                None,
                false,
            )
            .expect("render pdf");
            let mg_pdf = po.missing_glyphs.expect("pdf must report missing CJK glyphs");
            assert_eq!(mg_pdf.count, 6);
        }

        // 2.3: Bad coords (1e308, NaN) + giant_text_height=1e9
        let bad_dxf = dir.join("bad_coords.dxf");
        let bad_body = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
            "0\nSECTION\n2\nENTITIES\n",
            "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n100\n21\n0\n31\n0\n",
            "0\nLINE\n8\n0\n10\n100\n20\n0\n30\n0\n11\n100\n21\n50\n31\n0\n",
            "0\nLINE\n8\n0\n10\n1e308\n20\n0\n30\n0\n11\n-1e308\n21\n10\n31\n0\n",
            "0\nLINE\n8\n0\n10\nnan\n20\n0\n30\n0\n11\n10\n21\n10\n31\n0\n",
            "0\nTEXT\n8\n0\n10\n0\n20\n0\n30\n0\n40\n1e9\n1\nHUGE\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        fs::write(&bad_dxf, bad_body).unwrap();
        let ins = inspect_impl(bad_dxf.to_str().unwrap(), "Model", false).expect("inspect bad");
        assert_eq!(ins.probe.invalid_entities, 2);
        assert_eq!(ins.warning_counts.get("invalid_coordinates").copied(), Some(2));
        assert_eq!(ins.bbox_outliers_excluded, 1);
        let sb = ins.sheet_bbox.as_ref().unwrap();
        assert!(sb.xmax <= 101.0 && sb.ymax <= 51.0, "sheet_bbox inflated: {sb:?}");
        let st = stats_impl(bad_dxf.to_str().unwrap(), "Model", false, None, None)
            .expect("stats bad");
        assert!((st.total_linear_length - 150.0).abs() < 1e-3, "len={}", st.total_linear_length);

        // 2.4: Mutual recursion cycle_refs_count >= 1
        let cyc_dxf = dir.join("mutual_cycle.dxf");
        let cyc_body = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
            "0\nSECTION\n2\nBLOCKS\n",
            "0\nBLOCK\n8\n0\n2\nA\n70\n0\n10\n0\n20\n0\n30\n0\n3\nA\n1\n\n",
            "0\nINSERT\n8\n0\n2\nB\n10\n1\n20\n0\n30\n0\n0\nENDBLK\n8\n0\n",
            "0\nBLOCK\n8\n0\n2\nB\n70\n0\n10\n0\n20\n0\n30\n0\n3\nB\n1\n\n",
            "0\nINSERT\n8\n0\n2\nA\n10\n0\n20\n1\n30\n0\n0\nENDBLK\n8\n0\n",
            "0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
            "0\nINSERT\n8\n0\n2\nA\n10\n0\n20\n0\n30\n0\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        fs::write(&cyc_dxf, cyc_body).unwrap();
        let cins = inspect_impl(cyc_dxf.to_str().unwrap(), "Model", false).expect("inspect cycle");
        assert!(cins.cycle_refs_count >= 1);
        assert_eq!(cins.warning_counts.get("block_cycle_refs").copied(), Some(cins.cycle_refs_count));
        let cq = scene_ir::query_scene_entities_rs(
            cyc_dxf.to_str().unwrap(), "Model", None, &[], &[], None, false, 50,
        )
        .expect("query cycle");
        assert!(cq.cycle_refs_count >= 1);
        let cs = stats_impl(cyc_dxf.to_str().unwrap(), "Model", false, None, None)
            .expect("stats cycle");
        assert!(cs.cycle_refs_count >= 1);

        // 2.5: Pre-flight guards against negative LTYPE 73, DXF count bomb, OLE bomb
        let neg73 = dir.join("neg73.dxf");
        fs::write(
            &neg73,
            "0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLTYPE\n0\nLTYPE\n2\nBAD\n73\n-5\n0\nENDTAB\n0\nENDSEC\n0\nEOF\n",
        )
        .unwrap();
        let e1 = load_cad_doc(&neg73).err().expect("neg73 must fail cleanly");
        assert!(e1.contains("DxfReadError"), "err={e1}");

        let cnt_bomb = dir.join("cnt_bomb.dxf");
        fs::write(
            &cnt_bomb,
            "0\nSECTION\n2\nOBJECTS\n0\nACDBASSOCNETWORK\n90\n500000000\n0\nENDSEC\n0\nEOF\n",
        )
        .unwrap();
        let e2 = load_cad_doc(&cnt_bomb).err().expect("count bomb must fail");
        assert!(e2.contains("ResourceLimitExceeded"), "err={e2}");

        let ole_bomb = dir.join("ole_bomb.dxf");
        fs::write(
            &ole_bomb,
            "0\nSECTION\n2\nENTITIES\n0\nOLE2FRAME\n8\n0\n90\n500000000\n0\nENDSEC\n0\nEOF\n",
        )
        .unwrap();
        let e3 = load_cad_doc(&ole_bomb).err().expect("ole bomb must fail");
        assert!(e3.contains("ResourceLimitExceeded"), "err={e3}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase3_semantics_v11() {
        use acadrust::entities::{
            AttributeDefinition, Dimension, DimensionLinear, Ellipse, EntityType, LwPolyline,
            LwVertex,
        };
        use acadrust::types::{DxfVersion, Vector3};
        use acadrust::{CadDocument, DxfWriter};
        use std::fs;

        let dir = std::env::temp_dir().join(format!("cadpeek_p3_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 3.1: Partial ELLIPSE arc bbox matches SceneIR query union (not acadrust full-radius box)
        {
            let mut doc = CadDocument::with_version(DxfVersion::AC1027);
            let mut el = Ellipse::new();
            el.center = Vector3::new(100.0, 100.0, 0.0);
            el.major_axis = Vector3::new(40.0, 0.0, 0.0);
            el.minor_axis_ratio = 0.5;
            // Small arc near bottom (t in [4.5, 4.9], y around 80)
            el.start_parameter = 4.5;
            el.end_parameter = 4.9;
            doc.add_entity(EntityType::Ellipse(el)).unwrap();
            let mut attdef = AttributeDefinition::new(
                "TEMPLATE_ONLY".to_string(),
                "PROMPT".to_string(),
                "SHOULD_NOT_POLLUTE".to_string(),
            );
            attdef.insertion_point = Vector3::new(5000.0, 5000.0, 0.0);
            attdef.height = 5.0;
            doc.add_entity(EntityType::AttributeDefinition(attdef)).unwrap();
            let p = dir.join("p31_ellipse.dxf");
            DxfWriter::new(&doc).write_to_file(&p).unwrap();

            let ins = inspect_impl(p.to_str().unwrap(), "Model", false).expect("inspect p31");
            let q = scene_ir::query_scene_entities_rs(
                p.to_str().unwrap(),
                "Model",
                None,
                &[],
                &[],
                None,
                false,
                100,
            )
            .expect("query p31");
            let eb = ins.extents_bbox.as_ref().expect("extents_bbox");
            let ents: Vec<_> = q
                .entities
                .iter()
                .filter(|e| !matches!(e.etype.as_str(), "ATTDEF" | "STITCHED_TOKEN" | "RAY" | "XLINE"))
                .collect();
            assert_eq!(ents.len(), 1);
            let qb = ents[0].bbox;
            assert!(
                (eb.xmin - qb[0]).abs() < 0.05
                    && (eb.ymin - qb[1]).abs() < 0.05
                    && (eb.xmax - qb[2]).abs() < 0.05
                    && (eb.ymax - qb[3]).abs() < 0.05,
                "3.1 partial ellipse mismatch: extents={eb:?} vs query={qb:?}"
            );
            assert!(eb.ymax < 90.0, "partial ellipse must not expand to center+major_r (140): {eb:?}");
        }

        // 3.2: Even-Odd hole + island subtraction & duplicate-contour non-cancellation across measure/loops/audit
        {
            let rect = |x0: f64, y0: f64, x1: f64, y1: f64| -> LwPolyline {
                let mut p = LwPolyline::new();
                p.is_closed = true;
                for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
                    p.vertices.push(LwVertex::from_coords(x, y));
                }
                p
            };
            let mut doc = CadDocument::with_version(DxfVersion::AC1027);
            // Outer 100x100 (10000), duplicated to ensure no self-cancellation
            doc.add_entity(EntityType::LwPolyline(rect(0.0, 0.0, 100.0, 100.0))).unwrap();
            doc.add_entity(EntityType::LwPolyline(rect(0.0, 0.0, 100.0, 100.0))).unwrap();
            // Hole 60x60 (-3600)
            doc.add_entity(EntityType::LwPolyline(rect(20.0, 20.0, 80.0, 80.0))).unwrap();
            // Island 20x20 (+400) -> net = 6800, gross = 10000
            doc.add_entity(EntityType::LwPolyline(rect(40.0, 40.0, 60.0, 60.0))).unwrap();
            let p = dir.join("p32_evenodd.dxf");
            DxfWriter::new(&doc).write_to_file(&p).unwrap();

            let st = stats_impl(p.to_str().unwrap(), "Model", false, None, None).expect("stats p32");
            let lp = scene_ir::extract_closed_loops_rs(
                p.to_str().unwrap(),
                "Model",
                &[],
                None,
                0.0,
                false,
                50,
            )
            .expect("loops p32");
            let au = topology::audit_impl(p.to_str().unwrap(), "Model", false).expect("audit p32");
            assert!((st.total_net_area - 6800.0).abs() < 1e-2, "net={}", st.total_net_area);
            assert!((st.total_gross_area - 10000.0).abs() < 1e-2, "gross={}", st.total_gross_area);
            assert!((lp.total_net_area - 6800.0).abs() < 1e-2);
            assert!((lp.total_gross_area - 10000.0).abs() < 1e-2);
            assert!((au.total_net_area_cad - 6800.0).abs() < 1e-2);
            assert!((au.total_gross_area_cad - 10000.0).abs() < 1e-2);
        }

        // 3.3: Bilingual titleblock domain helpers + end-to-end structural title candidate
        {
            assert!(domains::titleblock::is_titleblock_label("DRAWN BY"));
            assert!(domains::titleblock::is_titleblock_label("校核"));
            assert!(domains::titleblock::is_explicit_title_label("DRAWING TITLE"));
            assert!(domains::titleblock::is_titleblock_boilerplate("SHEET 1 OF 3"));
            assert!(domains::titleblock::is_titleblock_boilerplate("PROJECT NAME AND ADDRESS"));
            assert!(!domains::titleblock::is_titleblock_boilerplate("PIER 4 PILE CAP REINFORCEMENT"));

            // Minimal ASME-style grid title block in bottom-right of 841x594 frame
            let mut dxf = String::from(
                "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
            );
            // Outer frame
            for (x0, y0, x1, y1) in [
                (0.0, 0.0, 841.0, 0.0),
                (841.0, 0.0, 841.0, 594.0),
                (841.0, 594.0, 0.0, 594.0),
                (0.0, 594.0, 0.0, 0.0),
                // Title block horizontal grid lines (x: 641..841, y: 0..100)
                (641.0, 0.0, 841.0, 0.0),
                (641.0, 25.0, 841.0, 25.0),
                (641.0, 50.0, 841.0, 50.0),
                (641.0, 75.0, 841.0, 75.0),
                (641.0, 100.0, 841.0, 100.0),
                // Vertical grid lines
                (641.0, 0.0, 641.0, 100.0),
                (700.0, 0.0, 700.0, 50.0),
                (841.0, 0.0, 841.0, 100.0),
            ] {
                dxf.push_str(&format!(
                    "0\nLINE\n8\n0\n10\n{x0}\n20\n{y0}\n30\n0\n11\n{x1}\n21\n{y1}\n31\n0\n"
                ));
            }
            for (x, y, h, s) in [
                (650.0, 84.0, 4.5, "ACME STRUCTURAL CONSULTING CO."),
                (650.0, 58.0, 8.0, "PIER 4 PILE CAP REINFORCEMENT"),
                (650.0, 34.0, 3.5, "DRAWN"),
                (710.0, 34.0, 3.5, "J. DOE"),
                (650.0, 10.0, 3.5, "SCALE"),
                (710.0, 10.0, 3.5, "1:50"),
            ] {
                dxf.push_str(&format!(
                    "0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n40\n{h}\n1\n{s}\n"
                ));
            }
            dxf.push_str("0\nENDSEC\n0\nEOF\n");
            let p = dir.join("p33_asme.dxf");
            fs::write(&p, dxf).unwrap();
            let ins = inspect_impl(p.to_str().unwrap(), "Model", false).expect("inspect p33");
            let tb = ins.title_block.expect("title_block detected");
            assert!(tb.drawing_title.is_none(), "no explicit TITLE label -> drawing_title stays null");
            let cand = tb.drawing_title_candidate.expect("drawing_title_candidate present");
            assert_eq!(cand.text, "PIER 4 PILE CAP REINFORCEMENT");
        }

        // 3.4: resolve_area_m2_calibration safety & unit_mismatch_warning suppression
        {
            let warn_cm_vs_mm =
                detect_unit_mismatch_from_texts(4, ["图中尺寸单位均以cm计"]).expect("raw warn");
            // Zero dims -> m2 = None, no spurious "$INSUNITS m2 mismatch" warning
            let (m0, src0, rsn0, emit0) =
                resolve_area_m2_calibration(None, None, 4, Some(0.001), Some(&warn_cm_vs_mm), None);
            assert!(m0.is_none());
            assert_eq!(src0, "uncalibrated");
            assert_eq!(rsn0.as_deref(), Some("no_calibrating_dimensions"));
            assert!(!emit0);

            // Consistent dims + note -> calibrated_dims_and_note, no warning
            let good_cal = CalibratedScale {
                value: 1.0,
                n_dims: 5,
                spread: 0.005,
                confidence: "high",
            };
            let (m1, src1, rsn1, emit1) = resolve_area_m2_calibration(
                None,
                None,
                4,
                Some(0.001),
                Some(&warn_cm_vs_mm),
                Some(&good_cal),
            );
            assert!((m1.unwrap() - 0.01).abs() < 1e-9);
            assert_eq!(src1, "calibrated_dims_and_note");
            assert!(rsn1.is_none());
            assert!(!emit1);

            // High-spread dims (>10%) + conflicting note/$INSUNITS -> m2 = None AND emit warning
            let bad_cal = CalibratedScale {
                value: 1.0,
                n_dims: 6,
                spread: 0.45,
                confidence: "low",
            };
            let (m2, src2, rsn2, emit2) = resolve_area_m2_calibration(
                None,
                None,
                4,
                Some(0.001),
                Some(&warn_cm_vs_mm),
                Some(&bad_cal),
            );
            assert!(m2.is_none());
            assert_eq!(src2, "uncalibrated");
            assert!(rsn2
                .as_deref()
                .unwrap_or("")
                .starts_with("dim_scale_spread_gt_10pct"));
            assert!(emit2);

            // End-to-end DXF with linear dimension verifying calibrated_scale
            let mut doc = CadDocument::with_version(DxfVersion::AC1027);
            doc.header.insertion_units = 4; // millimeters
            let mut lp = LwPolyline::new();
            lp.is_closed = true;
            for (x, y) in [(0.0, 0.0), (1000.0, 0.0), (1000.0, 1000.0), (0.0, 1000.0)] {
                lp.vertices.push(LwVertex::from_coords(x, y));
            }
            doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
            let mut dim = DimensionLinear::new(
                Vector3::new(0.0, 0.0, 0.0),
                Vector3::new(1000.0, 0.0, 0.0),
            );
            dim.base.definition_point = Vector3::new(1000.0, -100.0, 0.0);
            dim.base.text_middle_point = Vector3::new(500.0, -100.0, 0.0);
            doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
                .unwrap();
            let p = dir.join("p34_cal.dxf");
            DxfWriter::new(&doc).write_to_file(&p).unwrap();
            let st = stats_impl(p.to_str().unwrap(), "Model", false, None, None).expect("stats p34");
            assert_eq!(st.scale_source, "calibrated_dims_and_insunits");
            assert!((st.total_net_area_m2.unwrap() - 1.0).abs() < 1e-3);
        }

        // 3.5: degraded + deprecated needs_oda_fallback preserved + budget pruning + retrieval_hints
        {
            let mut big_texts = Vec::new();
            for i in 0..120 {
                big_texts.push(serde_json::json!({
                    "x": i as f64, "y": 10.0, "text": format!("SAMPLE_TEXT_ENTRY_{i:04}_PADDING_PAYLOAD"),
                    "type": "TEXT", "layer": "0", "aci": 7, "height": 3.0
                }));
            }
            let mut val = serde_json::json!({
                "ok": true,
                "active_layout": "Model",
                "title_block": {"drawing_title": "TEST SHEET", "grid": []},
                "texts": big_texts,
                "texts_total": 120,
                "texts_truncated": false,
                "dims": [],
                "dims_total": 0,
                "dims_truncated": false,
                "degraded": false,
                "needs_oda_fallback": false,
            });
            let before = serde_json::to_string(&val).unwrap().len();
            apply_inspect_token_budget(val.as_object_mut().unwrap(), 400, "sample.dwg");
            let after = serde_json::to_string(&val).unwrap().len();
            assert!(after < before, "budget must shrink payload: before={before} after={after}");
            assert!(after <= 400 * 4 + 512, "after={after}");
            assert_eq!(val["title_block"]["drawing_title"], "TEST SHEET");
            assert!(val["budget_pruned"].as_array().map(|a| !a.is_empty()).unwrap_or(false));
            assert!(val["retrieval_hints"].as_object().map(|o| !o.is_empty()).unwrap_or(false));
            // Default fields keep backward compatibility
            assert!(val.get("needs_oda_fallback").is_some());
            assert!(val.get("degraded").is_some());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase4_anti_overfitting_and_generalization() {
        use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, LineEdge};
        use acadrust::entities::{EntityType, Hatch};
        use acadrust::types::Vector2;
        use std::fs;

        let dir = std::env::temp_dir().join(format!("cadpeek_p4_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 4.1a: MTEXT soft-wrap CR/LF vs explicit \P
        assert_eq!(strip_mtext_formatting("分块长\r\n度在施工时"), "分块长度在施工时");
        assert_eq!(strip_mtext_formatting("hello\r\nworld"), "hello world");
        assert_eq!(strip_mtext_formatting("Line1\\PLine2"), "Line1\nLine2");

        // 4.1b: Degenerate (0,0)->(0,0) HATCH placeholder path skipped when real paths exist
        {
            let mut h = Hatch::new();
            let mut real_path = BoundaryPath::new();
            for ((x0, y0), (x1, y1)) in [
                ((1000.0, 2000.0), (1050.0, 2000.0)),
                ((1050.0, 2000.0), (1050.0, 2040.0)),
                ((1050.0, 2040.0), (1000.0, 2040.0)),
                ((1000.0, 2040.0), (1000.0, 2000.0)),
            ] {
                real_path.edges.push(BoundaryEdge::Line(LineEdge {
                    start: Vector2::new(x0, y0),
                    end: Vector2::new(x1, y1),
                }));
            }
            let mut degen_path = BoundaryPath::new();
            for _ in 0..4 {
                degen_path.edges.push(BoundaryEdge::Line(LineEdge {
                    start: Vector2::new(0.0, 0.0),
                    end: Vector2::new(0.0, 0.0),
                }));
            }
            h.paths.push(real_path);
            h.paths.push(degen_path);
            let bb = entity_raw_bbox_2d(&EntityType::Hatch(Box::new(h))).expect("hatch bbox");
            assert!(bb.0 >= 999.0 && bb.1 >= 1999.0, "degenerate (0,0) loop leaked into bbox: {bb:?}");
        }

        // Helper: build an engineering sheet (border + grid title block + design notes) rotated by `deg` and scaled by `sc`
        let build_sheet_dxf = |deg: f64, sc: f64, draw_no_val: &str, scale_val: &str| -> String {
            let rad = deg.to_radians();
            let (c, s) = (rad.cos(), rad.sin());
            let xf = |x: f64, y: f64| -> (f64, f64) {
                let sx = x * sc;
                let sy = y * sc;
                (sx * c - sy * s, sx * s + sy * c)
            };
            let mut dxf = String::from(
                "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
            );
            let lines = [
                // Outer border 841x594
                (0.0, 0.0, 841.0, 0.0),
                (841.0, 0.0, 841.0, 594.0),
                (841.0, 594.0, 0.0, 594.0),
                (0.0, 594.0, 0.0, 0.0),
                // Title block grid in bottom-right [641..841, 0..100]
                (641.0, 0.0, 841.0, 0.0),
                (641.0, 25.0, 841.0, 25.0),
                (641.0, 50.0, 841.0, 50.0),
                (641.0, 75.0, 841.0, 75.0),
                (641.0, 100.0, 841.0, 100.0),
                (641.0, 0.0, 641.0, 100.0),
                (700.0, 0.0, 700.0, 50.0),
                (841.0, 0.0, 841.0, 100.0),
            ];
            for (x0, y0, x1, y1) in lines {
                let (ax, ay) = xf(x0, y0);
                let (bx, by) = xf(x1, y1);
                dxf.push_str(&format!(
                    "0\nLINE\n8\n0\n10\n{ax}\n20\n{ay}\n30\n0\n11\n{bx}\n21\n{by}\n31\n0\n"
                ));
            }
            let texts = [
                (650.0, 84.0, 4.5, "ACME STRUCTURAL CONSULTING CO."),
                (650.0, 58.0, 8.0, "PIER 4 PILE CAP REINFORCEMENT"),
                (650.0, 34.0, 3.5, "DWG NO"),
                (710.0, 34.0, 3.5, draw_no_val),
                (650.0, 10.0, 3.5, "SCALE"),
                (710.0, 10.0, 3.5, scale_val),
                // Design notes block on top-left (4 aligned lines)
                (40.0, 520.0, 4.5, "GENERAL NOTES:"),
                (40.0, 510.0, 4.0, "1. ALL DIMENSIONS ARE IN MILLIMETERS UNLESS NOTED."),
                (40.0, 500.0, 4.0, "2. CONCRETE GRADE SHALL BE C35 PER SPEC."),
                (40.0, 490.0, 4.0, "3. REINFORCEMENT COVER SHALL BE 50MM MINIMUM."),
            ];
            for (x, y, h, txt) in texts {
                let (tx, ty) = xf(x, y);
                let th = h * sc;
                dxf.push_str(&format!(
                    "0\nTEXT\n8\n0\n10\n{tx}\n20\n{ty}\n30\n0\n40\n{th}\n50\n{deg}\n1\n{txt}\n"
                ));
            }
            dxf.push_str("0\nENDSEC\n0\nEOF\n");
            dxf
        };

        // 4.2 + 4.3: Upright (0 deg, 1x), Meter-scale (0 deg, 0.001x), Rotated 30 deg, Rotated 90 deg
        let p0 = dir.join("sheet_0.dxf");
        let p_m = dir.join("sheet_meter.dxf");
        let p30 = dir.join("sheet_30.dxf");
        let p90 = dir.join("sheet_90.dxf");
        fs::write(&p0, build_sheet_dxf(0.0, 1.0, "S1-04", "1:50")).unwrap();
        fs::write(&p_m, build_sheet_dxf(0.0, 0.001, "S1-04", "1:50")).unwrap();
        fs::write(&p30, build_sheet_dxf(30.0, 1.0, "S1-04", "1:50")).unwrap();
        fs::write(&p90, build_sheet_dxf(90.0, 1.0, "S1-04", "1:50")).unwrap();

        let i0 = inspect_impl(p0.to_str().unwrap(), "Model", false).expect("inspect 0");
        assert_eq!(i0.layout_rot_rad, 0.0);
        let im = inspect_impl(p_m.to_str().unwrap(), "Model", false).expect("inspect meter");
        let i30 = inspect_impl(p30.to_str().unwrap(), "Model", false).expect("inspect 30");
        let i90 = inspect_impl(p90.to_str().unwrap(), "Model", false).expect("inspect 90");

        for (tag, ins) in [("0deg", &i0), ("meter_0.001x", &im), ("rot30", &i30), ("rot90", &i90)] {
            let tb = ins.title_block.as_ref().unwrap_or_else(|| panic!("{tag}: missing title_block"));
            assert_eq!(tb.drawing_no.as_deref(), Some("S1-04"), "{tag}: drawing_no");
            assert_eq!(tb.scale.as_deref(), Some("1:50"), "{tag}: scale");
            assert_eq!(
                tb.drawing_title_candidate.as_ref().map(|c| c.text.as_str()),
                Some("PIER 4 PILE CAP REINFORCEMENT"),
                "{tag}: title candidate"
            );
            assert!(
                !ins.design_notes.is_empty(),
                "{tag}: design_notes lost under transform"
            );
            assert_eq!(ins.grid_tables.len(), i0.grid_tables.len(), "{tag}: grid_tables count");
        }
        assert!((i30.layout_rot_rad.to_degrees() - 30.0).abs() < 1.0);
        assert!((i90.layout_rot_rad.to_degrees() - 90.0).abs() < 1.0);

        // 4.4 + 4.5: Reject date in drawing_no & invalid scale into fields_rejected,
        // while NEVER falsely rejecting dotted/dashed drawing numbers like "11-19" or "7.5.2-2".
        for valid_no in ["11-19", "7.5.2-2", "8.2.2-7"] {
            let pv = dir.join(format!("sheet_ok_{valid_no}.dxf"));
            fs::write(&pv, build_sheet_dxf(0.0, 1.0, valid_no, "NTS")).unwrap();
            let iv = inspect_impl(pv.to_str().unwrap(), "Model", false).expect("inspect valid no");
            let tbv = iv.title_block.as_ref().expect("tb valid");
            assert_eq!(tbv.drawing_no.as_deref(), Some(valid_no), "valid drawing_no rejected: {valid_no}");
            assert_eq!(tbv.scale.as_deref(), Some("NTS"));
            assert!(tbv.fields_rejected.is_empty());
        }
        let p_bad = dir.join("sheet_bad_fields.dxf");
        fs::write(&p_bad, build_sheet_dxf(0.0, 1.0, "2022年9月12日", "张三")).unwrap();
        let ib = inspect_impl(p_bad.to_str().unwrap(), "Model", false).expect("inspect bad fields");
        let tb_b = ib.title_block.as_ref().expect("tb bad");
        assert!(tb_b.drawing_no.is_none(), "date must be rejected from drawing_no");
        assert!(tb_b.scale.is_none(), "person name must be rejected from scale");
        assert!(
            tb_b.fields_rejected.iter().any(|r| r.field == "drawing_no" && r.reason == "matches_date_format"),
            "missing drawing_no rejection: {:?}", tb_b.fields_rejected
        );
        assert!(
            tb_b.fields_rejected.iter().any(|r| r.field == "scale" && r.reason == "invalid_scale_format"),
            "missing scale rejection: {:?}", tb_b.fields_rejected
        );
        #[cfg(debug_assertions)]
        {
            let snap = rule_telemetry::snapshot();
            assert!(snap.get("titleblock.reject_drawing_no").copied().unwrap_or(0) >= 1);
            assert!(snap.get("layout.rotation_normalized").copied().unwrap_or(0) >= 2);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_audit_fixes_scale_date_horizontal_tb_upright_guard_and_geometry_invariance() {
        use acadrust::entities::{BoundaryEdge, BoundaryPath, Hatch, LineEdge, Spline};
        use acadrust::types::Vector3;
        use std::time::{SystemTime, UNIX_EPOCH};

        // 1. Audit #1: validate_title_scale MUST reject stray words/names containing "NA" / "无" / "NONE" / "FULL"
        for bad in ["TINA", "MANAGER", "DRAINAGE", "无锡分公司", "NONELECTRICAL", "FULLERTON", "张三"] {
            assert_eq!(
                validate_title_scale(bad),
                Some("invalid_scale_format"),
                "validate_title_scale falsely accepted {bad:?}"
            );
        }
        for good in ["1:100", "1:50, 1:100", "2/1", "NTS", "N/A", "(NTS)", "无", "见图", "示意", "FULL"] {
            assert_eq!(
                validate_title_scale(good),
                None,
                "validate_title_scale falsely rejected {good:?}"
            );
        }

        // 2. Audit #4: Date validation split (strict calendar date vs DATE field validator)
        for strict_ok in [
            "2022年9月12日",
            "2022.09.12",
            "2022-09",
            "20220912",
            "12 Sep 2022",
            "10-DEC-2026",
            "Sep 12, 2022",
            "2022-DEC-10",
            "September 2022",
        ] {
            assert!(is_strict_calendar_date(strict_ok), "strict missed {strict_ok:?}");
            assert!(is_valid_date_field(strict_ok), "date field missed {strict_ok:?}");
        }
        for not_strict_drawing_no in ["11-19", "7.5.2-2", "8.2.2-7", "S1-04", "DEC-01", "22.09.12"] {
            assert!(
                !is_strict_calendar_date(not_strict_drawing_no),
                "strict falsely matched {not_strict_drawing_no:?}"
            );
        }
        for date_field_ok in ["22.09.12", "22-09-12", "09/12/22", "12-Sep-22", "10 DEC 26", "Sep-22", "22.09"] {
            assert!(is_valid_date_field(date_field_ok), "date field rejected {date_field_ok:?}");
        }
        for bad_date in ["张三", "1:100", "A-101", "施工图", "TBD"] {
            assert!(!is_valid_date_field(bad_date), "date field accepted {bad_date:?}");
        }

        // 3. Audit #3B & #3C: SPLINE bbox invariance (do_rot=false vs do_rot=true @ 0°) &
        //    HATCH zero-extent degenerate path dropped anywhere (not only at origin (0,0)).
        let mut sp = Spline::new();
        sp.degree = 3;
        sp.control_points = vec![
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(10.0, 100.0, 0.0),
            Vector3::new(90.0, 100.0, 0.0),
            Vector3::new(100.0, 0.0, 0.0),
        ];
        sp.knots = vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
        let sp_ent = EntityType::Spline(sp);
        let doc_empty = CadDocument::new();
        let blk_empty = HashMap::new();
        let bb_norot = entity_bbox_rotated_indexed(&doc_empty, &sp_ent, &blk_empty, None, 1.0, 0.0, false)
            .expect("spline bbox !do_rot");
        let bb_rot0 = entity_bbox_rotated_indexed(&doc_empty, &sp_ent, &blk_empty, None, 1.0, 0.0, true)
            .expect("spline bbox do_rot");
        assert!((bb_norot.0 - bb_rot0.0).abs() < 1e-9);
        assert!((bb_norot.1 - bb_rot0.1).abs() < 1e-9);
        assert!((bb_norot.2 - bb_rot0.2).abs() < 1e-9);
        assert!((bb_norot.3 - bb_rot0.3).abs() < 1e-9);
        // Cubic Bezier peak is at y = 75.0, strictly below control-point hull y = 100.0
        assert!(bb_norot.3 < 80.0, "spline bbox fell back to control points: {bb_norot:?}");

        let mut h = Hatch::new();
        let mut p_degen = BoundaryPath::new();
        p_degen.edges.push(BoundaryEdge::Line(LineEdge {
            start: acadrust::types::Vector2::new(5000.0, 3000.0),
            end: acadrust::types::Vector2::new(5000.0, 3000.0),
        }));
        h.paths.push(p_degen);
        assert!(
            hatch_boundary_points_2d(&h).is_empty(),
            "zero-extent hatch loop at non-origin (5000,3000) must be dropped"
        );

        let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("cadpeek_audit_fixes_{ts}"));
        fs::create_dir_all(&dir).unwrap();

        // 4. Audit #2: Horizontal ISO/AIA title block where row 0 right column holds a short
        //    English title ("ROOF") or a title containing "ADDRESS" ("PUBLIC ADDRESS SYSTEM DIAGRAM")
        for expected_title in ["ROOF", "SITE", "INDEX", "PUBLIC ADDRESS SYSTEM DIAGRAM"] {
            let mut dxf = String::from("0\nSECTION\n2\nENTITIES\n");
            // Sheet border [0..841, 0..594] + horizontal 3-row title block [341..841, 0..90]
            // Left columns [341..560]: metadata (DRAWN / DWG NO / DATE);
            // Right column [560..841]: Row 0 [30..90] tall merged title cell, Row 1 [0..30] SCALE/SHEET
            let lines = [
                (0.0, 0.0, 841.0, 0.0),
                (841.0, 0.0, 841.0, 594.0),
                (841.0, 594.0, 0.0, 594.0),
                (0.0, 594.0, 0.0, 0.0),
                // Horizontal TB outer & internal grid
                (341.0, 0.0, 841.0, 0.0),
                (341.0, 30.0, 841.0, 30.0),
                (341.0, 60.0, 560.0, 60.0),
                (341.0, 90.0, 841.0, 90.0),
                (341.0, 0.0, 341.0, 90.0),
                (430.0, 0.0, 430.0, 90.0),
                (560.0, 0.0, 560.0, 90.0),
                (680.0, 0.0, 680.0, 30.0),
                (841.0, 0.0, 841.0, 90.0),
            ];
            for (x0, y0, x1, y1) in lines {
                dxf.push_str(&format!(
                    "0\nLINE\n8\n0\n10\n{x0}\n20\n{y0}\n30\n0\n11\n{x1}\n21\n{y1}\n31\n0\n"
                ));
            }
            let texts = [
                (350.0, 70.0, 3.5, "DWG NO"),
                (440.0, 70.0, 3.5, "A-101"),
                (350.0, 40.0, 3.5, "DATE"),
                (440.0, 40.0, 3.5, "12 Sep 2022"),
                (350.0, 10.0, 3.5, "SCALE"),
                (440.0, 10.0, 3.5, "1:100"),
                (575.0, 52.0, 8.5, expected_title),
                (575.0, 10.0, 3.5, "REV"),
                (695.0, 10.0, 3.5, "SHEET 1 OF 4"),
            ];
            for (x, y, h, txt) in texts {
                dxf.push_str(&format!(
                    "0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n40\n{h}\n50\n0\n1\n{txt}\n"
                ));
            }
            dxf.push_str("0\nENDSEC\n0\nEOF\n");
            let fp = dir.join(format!("horiz_{}.dxf", expected_title.replace(' ', "_")));
            fs::write(&fp, dxf).unwrap();
            let ins = inspect_impl(fp.to_str().unwrap(), "Model", false).unwrap();
            let tb = ins.title_block.as_ref().expect("horizontal title_block");
            assert_eq!(tb.date.as_deref(), Some("12 Sep 2022"), "EN date in horizontal TB");
            assert_eq!(
                tb.drawing_title_candidate.as_ref().map(|c| c.text.as_str()),
                Some(expected_title),
                "horizontal row-0 title candidate failed for {expected_title:?}: {:?}",
                tb.drawing_title_candidate
            );
        }

        // 5. Audit #3A: Upright 0° outer border & upright 0° title block + 37° tilted route main
        //    view holding >75% of all sheet characters -> MUST NOT rotate the upright title block!
        let mut dxf_mix = String::from("0\nSECTION\n2\nENTITIES\n");
        let mix_lines = [
            (0.0, 0.0, 841.0, 0.0),
            (841.0, 0.0, 841.0, 594.0),
            (841.0, 594.0, 0.0, 594.0),
            (0.0, 594.0, 0.0, 0.0),
            (641.0, 0.0, 841.0, 0.0),
            (641.0, 25.0, 841.0, 25.0),
            (641.0, 50.0, 841.0, 50.0),
            (641.0, 75.0, 841.0, 75.0),
            (641.0, 100.0, 841.0, 100.0),
            (641.0, 0.0, 641.0, 100.0),
            (700.0, 0.0, 700.0, 50.0),
            (841.0, 0.0, 841.0, 100.0),
        ];
        for (x0, y0, x1, y1) in mix_lines {
            dxf_mix.push_str(&format!(
                "0\nLINE\n8\n0\n10\n{x0}\n20\n{y0}\n30\n0\n11\n{x1}\n21\n{y1}\n31\n0\n"
            ));
        }
        // Upright 0° title block (~65 chars)
        let tb_texts = [
            (650.0, 84.0, 4.5, "ACME CONSULTING CO."),
            (650.0, 58.0, 8.0, "ROUTE ALIGNMENT PLAN"),
            (650.0, 34.0, 3.5, "DWG NO"),
            (710.0, 34.0, 3.5, "R-01"),
            (650.0, 10.0, 3.5, "DATE"),
            (710.0, 10.0, 3.5, "22.09.12"),
        ];
        for (x, y, h, txt) in tb_texts {
            dxf_mix.push_str(&format!(
                "0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n40\n{h}\n50\n0\n1\n{txt}\n"
            ));
        }
        // 37° tilted route corridor labels (~400 chars = >80% of all text on sheet!)
        for i in 0..16 {
            let x = 80.0 + (i as f64) * 32.0;
            let y = 180.0 + (i as f64) * 22.0;
            dxf_mix.push_str(&format!(
                "0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n40\n4.0\n50\n37\n1\nSTATION K{i}+250.00 ALIGNMENT\n"
            ));
        }
        dxf_mix.push_str("0\nENDSEC\n0\nEOF\n");
        let fp_mix = dir.join("upright_frame_tilted_route.dxf");
        fs::write(&fp_mix, dxf_mix).unwrap();
        let ins_mix = inspect_impl(fp_mix.to_str().unwrap(), "Model", false).unwrap();
        assert_eq!(
            ins_mix.layout_rot_rad, 0.0,
            "upright 0° border + title block MUST NOT be rotated by 37° route labels!"
        );
        let tb_mix = ins_mix.title_block.as_ref().expect("mixed title_block preserved");
        assert_eq!(tb_mix.drawing_no.as_deref(), Some("R-01"));
        assert_eq!(tb_mix.date.as_deref(), Some("22.09.12"));
        assert_eq!(
            tb_mix.drawing_title_candidate.as_ref().map(|c| c.text.as_str()),
            Some("ROUTE ALIGNMENT PLAN")
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
