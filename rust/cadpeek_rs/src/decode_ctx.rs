//! Explicit per-document text decoding, SHX font registry, MTEXT pre-adaptation,
//! `ATTRIB.embedded_mtext` & `ACAD_FIELD` resolution (v6 Pillar 1 & Pillar 2).
//!
//! Replaces the legacy `thread_local!` scope guard with an immutable,
//! `Send + Sync` `Arc<DocDecodeCtx>` bound to each loaded `CadDocument` (including
//! every child XREF document), guaranteeing:
//! - Mixed-codepage XREFs decode each document under its own `$DWGCODEPAGE` (`V6-14`).
//! - Bundled `.shx` files inside the drawing's own folder (`doc_dir`, `doc_dir/fonts`,
//!   `doc_dir/shx`) are discovered automatically without `CADPEEK_SHX_DIR` (`V6-20`).
//! - Lossless MTEXT adaptation around `acadrust-0.6.9` edge cases (`\t`, `\C1;2400`,
//!   empty-denominator `\S+0.05;`, `\O/\o/\K/\k`, and `\M+1..5` via `acadrust`'s native
//!   `decode_legacy_escapes_in`) (`V6-01`).
//! - Complete R2018+ multiline `ATTRIB.embedded_mtext` & `ACAD_FIELD` extraction (`V6-17`).

use crate::shx_font::ShxFontRegistry;
use acadrust::entities::{AttributeDefinition, AttributeEntity};
use acadrust::io::dxf::code_page::{decode_legacy_escapes_in, encoding_from_code_page, LegacyEncoding};
use acadrust::objects::ObjectType;
use acadrust::types::Handle;
use acadrust::CadDocument;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// Explicit per-document text decoding & SHX resolution context (`Send + Sync`, zero TLS).
pub struct DocDecodeCtx {
    pub code_page_name: String,
    pub legacy_encoding: LegacyEncoding,
    pub doc_dir: Option<PathBuf>,
    pub shx_registry: Arc<ShxFontRegistry>,
    /// Pre-evaluated dynamic `AcDbField` values (`DIESEL` / `AcVar` / `AcExpr` / `AcObjProp`),
    /// indexed by field handle and host entity handle so stale `"####"` caches never leak.
    pub field_values: HashMap<u64, String>,
    undecodable_percent_codes: AtomicUsize,
    rebar_font_inferred_by_name: AtomicBool,
}

impl std::fmt::Debug for DocDecodeCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocDecodeCtx")
            .field("code_page_name", &self.code_page_name)
            .field("doc_dir", &self.doc_dir)
            .finish()
    }
}

/// Optional domain-registered hook for translating private-use font escape codes
/// (e.g. structural rebar `.shx` glyphs `%%130..134`) without kernel-to-domain imports.
pub type PrivatePuaDecoderFn = fn(
    raw: &str,
    font_name: &str,
    shx_registry: Option<&ShxFontRegistry>,
) -> Option<(String, bool)>;

static PRIVATE_PUA_DECODER: std::sync::OnceLock<PrivatePuaDecoderFn> =
    std::sync::OnceLock::new();

pub fn register_private_pua_decoder(f: PrivatePuaDecoderFn) {
    let _ = PRIVATE_PUA_DECODER.set(f);
}

#[inline]
fn apply_private_pua_decoder(
    raw: &str,
    font_name: &str,
    shx_registry: Option<&ShxFontRegistry>,
) -> (String, bool) {
    crate::ensure_domain_hooks_registered();
    if let Some(hook) = PRIVATE_PUA_DECODER.get() {
        if let Some(res) = hook(raw, font_name, shx_registry) {
            return res;
        }
    }
    (raw.to_string(), false)
}

impl DocDecodeCtx {
    /// Build a fresh per-document decode context from `doc` and its optional on-disk `source_path`.
    pub fn from_doc(doc: &CadDocument, source_path: Option<&Path>) -> Arc<Self> {
        let code_page_name = doc.header.code_page.trim().to_string();
        let legacy_encoding = encoding_from_code_page(&code_page_name)
            .unwrap_or_else(|| LegacyEncoding::from(encoding_rs::WINDOWS_1252));
        let doc_dir = source_path
            .and_then(|p| p.parent())
            .filter(|d| !d.as_os_str().is_empty())
            .map(Path::to_path_buf);
        let shx_registry = ShxFontRegistry::for_doc_dir(doc_dir.as_deref());
        // Pre-evaluate AcDbField objects (DIESEL / AcVar / AcExpr / AcObjProp) via cad-enablers
        let mut field_values: HashMap<u64, String> = HashMap::new();
        for entry in cad_enablers::evaluate_document_fields(doc, None) {
            if let Some(ev) = entry.evaluated_text.as_deref().map(str::trim) {
                if !ev.is_empty() && ev != "####" {
                    if let Some(fh_hex) = entry.field_handle.as_deref() {
                        if let Ok(fh) = u64::from_str_radix(fh_hex.trim_start_matches("0x"), 16) {
                            field_values.insert(fh, ev.to_string());
                        }
                    }
                    if let Ok(hh) = u64::from_str_radix(entry.host_handle.trim_start_matches("0x"), 16) {
                        field_values.entry(hh).or_insert_with(|| ev.to_string());
                    }
                }
            }
        }
        crate::cad_trace!(
            "text.decode",
            "code_page" => &code_page_name,
            "has_doc_dir" => doc_dir.is_some(),
            "evaluated_fields" => field_values.len()
        );
        Arc::new(Self {
            code_page_name,
            legacy_encoding,
            doc_dir,
            shx_registry,
            field_values,
            undecodable_percent_codes: AtomicUsize::new(0),
            rebar_font_inferred_by_name: AtomicBool::new(false),
        })
    }

    /// Build a context from a raw `$DWGCODEPAGE` string (for unit tests or synthetic snippets).
    pub fn from_code_page(code_page: &str) -> Arc<Self> {
        let code_page_name = code_page.trim().to_string();
        let legacy_encoding = encoding_from_code_page(&code_page_name)
            .unwrap_or_else(|| LegacyEncoding::from(encoding_rs::WINDOWS_1252));
        Arc::new(Self {
            code_page_name,
            legacy_encoding,
            doc_dir: None,
            shx_registry: ShxFontRegistry::global_snapshot(),
            field_values: HashMap::new(),
            undecodable_percent_codes: AtomicUsize::new(0),
            rebar_font_inferred_by_name: AtomicBool::new(false),
        })
    }

    /// Decode Latin-1 mojibake bytes (e.g. OLE/BIFF8 cell strings) using this document's explicit
    /// `$DWGCODEPAGE` encoding first (`P1-G`), falling back to GB18030 only when the decoded result
    /// contains valid CJK characters without decode errors.
    pub fn decode_latin1_mojibake(&self, s: &str) -> String {
        if s.is_empty()
            || !s.chars().all(|c| (c as u32) <= 0xFF)
            || !s.chars().any(|c| (0x80..=0xFF).contains(&(c as u32)))
        {
            return s.to_string();
        }
        let bytes: Vec<u8> = s.chars().map(|c| c as u8).collect();
        let cp_up = self.code_page_name.to_ascii_uppercase();
        let primary: Option<&'static encoding_rs::Encoding> = if cp_up.contains("932") || cp_up.contains("SJIS") {
            Some(encoding_rs::SHIFT_JIS)
        } else if cp_up.contains("950") || cp_up.contains("BIG5") {
            Some(encoding_rs::BIG5)
        } else if cp_up.contains("949") || cp_up.contains("KSC") {
            Some(encoding_rs::EUC_KR)
        } else if cp_up.contains("936") || cp_up.contains("GB") {
            Some(encoding_rs::GB18030)
        } else {
            None
        };
        let has_cjk = |dec: &str| {
            dec.chars().any(|c| {
                ('\u{3000}'..='\u{30FF}').contains(&c)
                    || ('\u{4E00}'..='\u{9FFF}').contains(&c)
                    || ('\u{AC00}'..='\u{D7AF}').contains(&c)
            })
        };
        if let Some(enc) = primary {
            let (decoded, _, had_errors) = enc.decode(&bytes);
            if !had_errors && has_cjk(&decoded) {
                return decoded.into_owned();
            }
        }
        let (decoded, _, had_errors) = encoding_rs::GB18030.decode(&bytes);
        if !had_errors && has_cjk(&decoded) {
            decoded.into_owned()
        } else {
            s.to_string()
        }
    }

    /// Process-wide stateless fallback context (Western ANSI_1252 + global SHX snapshot) for
    /// document-independent helpers. Never uses `thread_local!`.
    pub fn default_western() -> Arc<Self> {
        static BASE: OnceLock<(String, LegacyEncoding)> = OnceLock::new();
        let (cp, enc) = BASE.get_or_init(|| {
            (
                "ANSI_1252".to_string(),
                LegacyEncoding::from(encoding_rs::WINDOWS_1252),
            )
        });
        Arc::new(Self {
            code_page_name: cp.clone(),
            legacy_encoding: *enc,
            doc_dir: None,
            shx_registry: ShxFontRegistry::global_snapshot(),
            field_values: HashMap::new(),
            undecodable_percent_codes: AtomicUsize::new(0),
            rebar_font_inferred_by_name: AtomicBool::new(false),
        })
    }

    /// Snapshot accumulated `(undecodable_percent_codes, rebar_font_inferred_by_name)` telemetry.
    pub fn snapshot_telemetry(&self) -> (usize, bool) {
        (
            self.undecodable_percent_codes.load(Ordering::Relaxed),
            self.rebar_font_inferred_by_name.load(Ordering::Relaxed),
        )
    }

    /// Merge telemetry recorded on a child context (e.g. a resolved XREF) into this parent context.
    pub fn merge_telemetry_from(&self, other: &DocDecodeCtx) {
        let (u, r) = other.snapshot_telemetry();
        if u > 0 {
            self.undecodable_percent_codes
                .fetch_add(u, Ordering::Relaxed);
        }
        if r {
            self.rebar_font_inferred_by_name
                .store(true, Ordering::Relaxed);
        }
    }

    /// Decode a legacy byte slice (AcGi `ProxyLegacyText`, EMF/WMF ANSI records) using this
    /// document's explicit `$DWGCODEPAGE` encoding (never hardcoding `GB18030`).
    pub fn decode_legacy_bytes(&self, bytes: &[u8]) -> String {
        if bytes.is_empty() {
            return String::new();
        }
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        let slice = &bytes[..end];
        if slice.is_empty() {
            return String::new();
        }
        if let Ok(s) = std::str::from_utf8(slice) {
            return crate::strip_control_chars_c0_c1(s.to_string());
        }
        let (decoded, _) = self.legacy_encoding.decode_without_bom_handling(slice);
        crate::strip_control_chars_c0_c1(decoded.into_owned())
    }

    /// Decode single-line CAD text (`TEXT`, single-line `ATTRIB`, layout/layer names, etc.)
    /// honoring this document's SHX registry (glyph-first rebar), `$DWGCODEPAGE` `%%nnn`,
    /// `\M+1..5` & `\U+XXXX` (including UTF-16 surrogates via `acadrust`), and C0/C1 stripping.
    pub fn decode_text(&self, raw: &str, font_name: &str) -> String {
        if raw.is_empty() {
            return String::new();
        }
        let (decoded, undecodable, rebar_inferred) = decode_cad_text_with_registry(
            raw,
            font_name,
            &self.code_page_name,
            self.legacy_encoding,
            Some(&self.shx_registry),
        );
        if undecodable > 0 {
            self.undecodable_percent_codes
                .fetch_add(undecodable, Ordering::Relaxed);
        }
        if rebar_inferred {
            self.rebar_font_inferred_by_name
                .store(true, Ordering::Relaxed);
        }
        decoded
    }

    /// Decode & strip AutoCAD MTEXT formatting with lossless pre-adaptation around `acadrust-0.6.9`
    /// edge cases (`\t`, `\C1;2400`, empty-denominator `\S+0.05;`, `\O/\o/\K/\k`, `\M+1..5`).
    pub fn strip_mtext(&self, raw: &str, font_name: &str) -> String {
        if raw.is_empty() {
            return String::new();
        }
        use acadrust::entities::mtext_format::{parse_mtext, StackingType};
        let (with_rebar, inferred_by_name) =
            apply_private_pua_decoder(raw, font_name, Some(&self.shx_registry));
        if inferred_by_name {
            self.rebar_font_inferred_by_name
                .store(true, Ordering::Relaxed);
        }

        let pre = preprocess_mtext_for_acadrust(&with_rebar, self.legacy_encoding);
        let doc = parse_mtext(&pre, false);

        let mut lines: Vec<String> = Vec::with_capacity(doc.paragraphs.len());
        for para in &doc.paragraphs {
            let mut line_buf = String::new();
            for span in &para.spans {
                if let Some(ref st) = span.stacking {
                    let nt_raw = self.decode_text(&st.numerator, font_name);
                    let dt_raw = self.decode_text(&st.denominator, font_name);
                    let nt = nt_raw.trim();
                    let dt = dt_raw.trim();
                    let cleaned = match st.stacking_type {
                        StackingType::Limit => {
                            if dt.is_empty() {
                                crate::map_unicode_superscript(nt)
                                    .unwrap_or_else(|| nt.to_string())
                            } else if nt.is_empty() {
                                crate::map_unicode_subscript(dt)
                                    .unwrap_or_else(|| dt.to_string())
                            } else if let (Some(pos), Some(neg)) =
                                (nt.strip_prefix('+'), dt.strip_prefix('-'))
                            {
                                if !pos.is_empty() && pos == neg {
                                    format!("±{pos}")
                                } else {
                                    format!("{nt}/{dt}")
                                }
                            } else {
                                format!("{nt}/{dt}")
                            }
                        }
                        StackingType::Diagonal => {
                            if dt.is_empty() {
                                nt.to_string()
                            } else if nt.is_empty() {
                                dt.to_string()
                            } else {
                                format!("{nt}/{dt}")
                            }
                        }
                        StackingType::Horizontal => {
                            if dt.is_empty() {
                                nt.to_string()
                            } else if nt.is_empty() {
                                dt.to_string()
                            } else {
                                format!("{nt}/{dt}")
                            }
                        }
                        StackingType::Decimal => {
                            if dt.is_empty() {
                                nt.to_string()
                            } else if nt.is_empty() {
                                format!(".{dt}")
                            } else {
                                format!("{nt}.{dt}")
                            }
                        }
                    };
                    if line_buf
                        .chars()
                        .last()
                        .is_some_and(|ch| ch.is_ascii_digit())
                        && cleaned
                            .chars()
                            .next()
                            .is_some_and(|ch| ch.is_ascii_digit())
                    {
                        line_buf.push(' ');
                    }
                    line_buf.push_str(&cleaned);
                } else {
                    let decoded_span = self.decode_text(&span.text, font_name);
                    for ch in decoded_span.chars() {
                        if ch == '\u{00A0}' || ch == '\t' {
                            line_buf.push(' ');
                        } else {
                            line_buf.push(ch);
                        }
                    }
                }
            }
            for sub in line_buf.replace('\r', "").split('\n') {
                let mut collapsed = String::with_capacity(sub.len());
                let mut prev_ws = true;
                for ch in sub.chars() {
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
        }
        lines.join("\n")
    }

    /// Resolve an entity's extension dictionary (`xdictionary -> ACAD_FIELD`) evaluated text if present.
    pub fn resolve_entity_field_text(
        &self,
        doc: &CadDocument,
        xdict: Option<Handle>,
        font_name: &str,
    ) -> Option<String> {
        let xd_h = xdict.filter(|h| !h.is_null())?;
        let ObjectType::Dictionary(xd) = doc.objects.get(&xd_h)? else {
            return None;
        };
        let field_h = xd
            .entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("ACAD_FIELD"))
            .map(|(_, h)| *h)?;
        // Prefer dynamically evaluated DIESEL/AcVar/AcExpr field text over stale DWG cache ("####").
        let raw = if let Some(eval_txt) = self.field_values.get(&field_h.value()) {
            eval_txt.clone()
        } else {
            resolve_field_handle_recursive(doc, field_h, 0)
        };
        if raw.trim().is_empty() {
            return None;
        }
        let cleaned = if raw.contains("\\P") || raw.contains("{\\") {
            self.strip_mtext(&raw, font_name)
        } else {
            self.decode_text(&raw, font_name)
        };
        let trimmed = cleaned.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    /// Authoritative `AttributeEntity` text extractor (`V6-17`):
    /// 1. `xdictionary -> ACAD_FIELD` dynamic field value (if cached & non-empty)
    /// 2. R2018+ `att.embedded_mtext` (full multiline MTEXT payload, parsed via `strip_mtext`)
    /// 3. Multiline / MTEXT-formatted `att.value` (`is_multiline` or contains `\P` / `{\`)
    /// 4. Plain single-line `att.value` via `decode_text`.
    pub fn extract_attrib_text(
        &self,
        doc: &CadDocument,
        att: &AttributeEntity,
        font_name: &str,
    ) -> String {
        if let Some(fld) =
            self.resolve_entity_field_text(doc, att.common.xdictionary_handle, font_name)
        {
            if !fld.is_empty() && fld != "####" {
                return fld;
            }
        }
        if let Some(mt) = att.embedded_mtext.as_deref() {
            if !mt.value.trim().is_empty() {
                let mt_font = doc
                    .text_styles
                    .get(&mt.style)
                    .map(|s| s.font_file.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(font_name);
                let s = self.strip_mtext(&mt.value, mt_font);
                if !s.trim().is_empty() {
                    return s.trim().to_string();
                }
            }
        }
        if att.is_multiline || att.value.contains("\\P") || att.value.contains("{\\") {
            let s = self.strip_mtext(&att.value, font_name);
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
        self.decode_text(&att.value, font_name).trim().to_string()
    }

    /// Authoritative `AttributeDefinition` text extractor (parallels `extract_attrib_text`).
    pub fn extract_attdef_text(
        &self,
        doc: &CadDocument,
        ad: &AttributeDefinition,
        font_name: &str,
        raw_fallback: &str,
    ) -> String {
        if let Some(fld) =
            self.resolve_entity_field_text(doc, ad.common.xdictionary_handle, font_name)
        {
            if !fld.is_empty() && fld != "####" {
                return fld;
            }
        }
        if let Some(mt) = ad.embedded_mtext.as_deref() {
            if !mt.value.trim().is_empty() {
                let mt_font = doc
                    .text_styles
                    .get(&mt.style)
                    .map(|s| s.font_file.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(font_name);
                let s = self.strip_mtext(&mt.value, mt_font);
                if !s.trim().is_empty() {
                    return s.trim().to_string();
                }
            }
        }
        if ad.is_multiline || raw_fallback.contains("\\P") || raw_fallback.contains("{\\") {
            let s = self.strip_mtext(raw_fallback, font_name);
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
        self.decode_text(raw_fallback, font_name).trim().to_string()
    }
}

fn resolve_field_handle_recursive(doc: &CadDocument, handle: Handle, depth: usize) -> String {
    if depth > 8 || handle.is_null() {
        return String::new();
    }
    match doc.objects.get(&handle) {
        Some(ObjectType::Field(_)) | Some(ObjectType::FieldList(_)) => {
            crate::resolve_field_object_text(doc, handle, depth)
        }
        Some(ObjectType::Dictionary(d)) => {
            if let Some((_, fh)) = d
                .entries
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("TEXT"))
            {
                return resolve_field_handle_recursive(doc, *fh, depth + 1);
            }
            for (_, fh) in &d.entries {
                let piece = resolve_field_handle_recursive(doc, *fh, depth + 1);
                if !piece.is_empty() {
                    return piece;
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

/// Normalize lowercase `\m+N` / `\u+` escapes to uppercase so `acadrust::io::dxf::code_page::decode_legacy_escapes_in`
/// handles all `\M+1..5` (Shift-JIS, Big5, EUC-KR, Johab, GBK) and `\U+XXXX` (incl. UTF-16 surrogates).
fn decode_mif_and_unicode_escapes(s: &str, legacy_encoding: LegacyEncoding) -> String {
    let has_mif = s.contains("\\M+") || s.contains("\\m+");
    let has_uni = s.contains("\\U+") || s.contains("\\u+");
    if !has_mif && !has_uni {
        return s.to_string();
    }
    let normalized = if s.contains("\\m+") || s.contains("\\u+") {
        s.replace("\\m+", "\\M+").replace("\\u+", "\\U+")
    } else {
        s.to_string()
    };
    decode_legacy_escapes_in(&normalized, legacy_encoding)
}

/// Full explicit decoder using a supplied `ShxFontRegistry` and `$DWGCODEPAGE` (zero TLS).
pub fn decode_cad_text_with_registry(
    raw: &str,
    font_name: &str,
    code_page: &str,
    legacy_encoding: LegacyEncoding,
    shx_registry: Option<&ShxFontRegistry>,
) -> (String, usize, bool) {
    if raw.is_empty() {
        return (String::new(), 0, false);
    }
    let (s, rebar_inferred) = apply_private_pua_decoder(raw, font_name, shx_registry);
    let (after_pct, undecodable) = crate::decode_dxf_percent_codepoints_cp(&s, code_page);
    let after_esc = decode_mif_and_unicode_escapes(&after_pct, legacy_encoding);
    let cleaned = crate::strip_control_chars_c0_c1(after_esc);
    (cleaned, undecodable, rebar_inferred)
}

/// Deterministic single-pass MTEXT pre-adapter before `acadrust::entities::mtext_format::parse_mtext` (`V6-01`):
/// 1. Decodes `\M+1..5` (Shift-JIS/Big5/EUC-KR/Johab/GBK) & `\U+XXXX` via `acadrust`.
/// 2. Normalizes binary-DWG soft `\r`/`\n` line-wraps while keeping explicit `\P`/`\N`.
/// 3. Converts `\X` (dimension line separator) to `\P`.
/// 4. Outside `\p...;` paragraph headers, converts body tab `\t` (not followed by `<num>;`)
///    into real `'\t'` so `acadrust` `parser.rs:636` never swallows the remainder of the paragraph.
/// 5. Inserts empty `{}` after `\C<n>;` (and `\c`, `\H`, `\W`, `\Q`, `\T`, `\A`) when immediately
///    followed by text digits (e.g. `\C1;2400` -> `\C1;{}2400`) so `acadrust`'s greedy gradient-color
///    scanner (`parser.rs:675`) never eats pure-numeric text bodies!
pub(crate) fn preprocess_mtext_for_acadrust(raw: &str, legacy_encoding: LegacyEncoding) -> String {
    let raw_decoded = decode_mif_and_unicode_escapes(raw, legacy_encoding);
    let chars: Vec<char> = raw_decoded.chars().collect();
    let n = chars.len();
    let mut pre = String::with_capacity(raw_decoded.len() + 16);
    let mut i = 0usize;
    while i < n {
        let c = chars[i];
        if c == '\r' || c == '\n' {
            i += 1;
            while i < n && (chars[i] == '\r' || chars[i] == '\n') {
                i += 1;
            }
            if pre
                .chars()
                .last()
                .is_some_and(|p| p.is_ascii_alphanumeric())
                && chars
                    .get(i)
                    .copied()
                    .is_some_and(|nx| nx.is_ascii_alphanumeric())
            {
                pre.push(' ');
            }
            continue;
        }
        if c == '\\' && i + 1 < n {
            let nx = chars[i + 1];
            match nx {
                '\\' | '{' | '}' => {
                    pre.push('\\');
                    pre.push(nx);
                    i += 2;
                    continue;
                }
                'X' => {
                    pre.push_str("\\P");
                    i += 2;
                    continue;
                }
                't' => {
                    // Body tab `\t` vs rare semicolon-terminated numeric tab-stop `\t4;`
                    let mut j = i + 2;
                    let mut has_digit = false;
                    while j < n && (chars[j].is_ascii_digit() || chars[j] == '.') {
                        if chars[j].is_ascii_digit() {
                            has_digit = true;
                        }
                        j += 1;
                    }
                    if has_digit && j < n && chars[j] == ';' {
                        for &ch in &chars[i..=j] {
                            pre.push(ch);
                        }
                        i = j + 1;
                    } else {
                        pre.push('\t');
                        i += 2;
                    }
                    continue;
                }
                'p' => {
                    // Paragraph formatting header `\p...;` — copy verbatim up to `;`
                    if let Some(rel_semi) = chars[i + 2..].iter().position(|&ch| ch == ';') {
                        let end = i + 2 + rel_semi;
                        for &ch in &chars[i..=end] {
                            pre.push(ch);
                        }
                        i = end + 1;
                        continue;
                    }
                }
                'C' | 'c' | 'H' | 'W' | 'Q' | 'T' | 'A' => {
                    if let Some(rel_semi) = chars[i + 2..].iter().position(|&ch| ch == ';') {
                        let end = i + 2 + rel_semi;
                        for &ch in &chars[i..=end] {
                            pre.push(ch);
                        }
                        i = end + 1;
                        // Guard against acadrust `parse_aci_color` / truecolor consuming trailing
                        // body digits (`\C1;2400`, `\c1;2400`, `\C1;100;200`) by terminating with `{}` (`P1-8`).
                        if matches!(nx, 'C' | 'c')
                            && i < n
                            && (chars[i].is_ascii_digit()
                                || chars[i] == '+'
                                || chars[i] == '-'
                                || chars[i] == '.')
                        {
                            pre.push_str("{}");
                        }
                        continue;
                    }
                }
                _ => {}
            }
        }
        pre.push(c);
        i += 1;
    }
    pre
}
