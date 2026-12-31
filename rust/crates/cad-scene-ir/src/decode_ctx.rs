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
use acadrust::io::dxf::code_page::{encoding_from_code_page, LegacyEncoding};
use acadrust::objects::ObjectType;
use acadrust::types::Handle;
use acadrust::CadDocument;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// Explicit per-document text decoding & SHX resolution context (`Send + Sync`, zero TLS).
pub struct DocDecodeCtx {
    pub code_page_name: String,
    pub legacy_encoding: LegacyEncoding,
    pub doc_dir: Option<PathBuf>,
    pub shx_registry: Arc<ShxFontRegistry>,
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

/// Text syntax AutoCAD applies to a host entity's stored value.
///
/// Only MTEXT and multiline attributes parse MTEXT codes (`\P`, `{\f…;}`, `\H…;`);
/// single-line TEXT/ATTRIB/ATTDEF decode just `%%x`, `\U+` and `\M+`, so a backslash
/// there is literal (Windows/UNC paths, FileName fields). The decoder is chosen from the
/// host, never guessed from whether the value happens to contain `\P` or `{\`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostTextSyntax {
    /// TEXT, single-line ATTRIB/ATTDEF: decoded with `DocDecodeCtx::decode_text`.
    SingleLine,
    /// MTEXT, multiline ATTRIB/ATTDEF: decoded with `DocDecodeCtx::strip_mtext`.
    MText,
}

impl HostTextSyntax {
    fn multiline(is_multiline: bool, has_embedded_mtext: bool) -> Self {
        if is_multiline || has_embedded_mtext {
            Self::MText
        } else {
            Self::SingleLine
        }
    }

    pub fn of_attrib(att: &AttributeEntity) -> Self {
        Self::multiline(att.is_multiline, att.embedded_mtext.is_some())
    }

    pub fn of_attdef(ad: &AttributeDefinition) -> Self {
        Self::multiline(ad.is_multiline, ad.embedded_mtext.is_some())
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
    if cad_kernel::domain_lexicons_disabled() {
        return (raw.to_string(), false);
    }
    crate::ensure_domain_hooks_bootstrapped();
    if let Some(hook) = PRIVATE_PUA_DECODER.get() {
        if let Some(res) = hook(raw, font_name, shx_registry) {
            return res;
        }
    }
    (raw.to_string(), false)
}

/// Normalize `path.parent()` so bare filenames (`"d.dxf"`) resolve to `"."`
/// instead of being dropped as empty `Some("")`.
pub fn parent_dir_or_dot(path: &Path) -> Option<&Path> {
    match path.parent() {
        Some(p) if p.as_os_str().is_empty() => Some(Path::new(".")),
        other => other,
    }
}

impl DocDecodeCtx {
    /// Build a fresh per-document decode context from `doc` and its optional on-disk `source_path`.
    pub fn from_doc(doc: &CadDocument, source_path: Option<&Path>) -> Arc<Self> {
        let code_page_name = doc.header.code_page.trim().to_string();
        let legacy_encoding = encoding_from_code_page(&code_page_name)
            .unwrap_or_else(|| LegacyEncoding::from(encoding_rs::WINDOWS_1252));
        let doc_dir = source_path
            .and_then(parent_dir_or_dot)
            .map(Path::to_path_buf);
        let shx_registry = ShxFontRegistry::for_doc_dir(doc_dir.as_deref());
        crate::cad_trace!(
            "text.decode",
            "code_page" => &code_page_name,
            "has_doc_dir" => doc_dir.is_some()
        );
        Arc::new(Self {
            code_page_name,
            legacy_encoding,
            doc_dir,
            shx_registry,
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
            undecodable_percent_codes: AtomicUsize::new(0),
            rebar_font_inferred_by_name: AtomicBool::new(false),
        })
    }

    /// Only reinterpret Latin-1 bytes when the drawing declares a matching CJK code page.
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
        s.to_string()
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

    /// GDT font runs have already been expanded. Decode the remaining cell
    /// text using the drawing's code page and the GD&T diameter glyph.
    pub(crate) fn decode_gdt_cell(&self, raw: &str) -> String {
        let (text, undecodable) = decode_text_codes(raw, &self.code_page_name, self.legacy_encoding, '⌀');
        if undecodable > 0 {
            self.undecodable_percent_codes.fetch_add(undecodable, Ordering::Relaxed);
        }
        text
    }

    /// Decode & strip AutoCAD MTEXT formatting with lossless pre-adaptation around `acadrust-0.6.9`
    /// edge cases (`\t`, `\C1;2400`, empty-denominator `\S+0.05;`, `\O/\o/\K/\k`, `\M+1..5`).
    pub fn strip_mtext(&self, raw: &str, font_name: &str) -> String {
        if raw.is_empty() {
            return String::new();
        }
        Self::plain_mtext(&self.decode_mtext_spans(raw, font_name))
    }

    /// Plain text of a TOLERANCE. Unlike MTEXT it separates its rows with a stored `^J`.
    pub fn strip_tolerance(&self, raw: &str) -> String {
        self.strip_mtext(&raw.replace("^J", "\n"), "")
    }

    /// Keep acadrust's paragraph and span properties while resolving the same
    /// legacy glyphs and engineering symbols used by inspect and query.
    pub fn decode_mtext_spans(
        &self,
        raw: &str,
        font_name: &str,
    ) -> acadrust::entities::mtext_format::MTextDocument {
        let (with_rebar, inferred_by_name) =
            apply_private_pua_decoder(raw, font_name, Some(&self.shx_registry));
        if inferred_by_name {
            self.rebar_font_inferred_by_name
                .store(true, Ordering::Relaxed);
        }

        let mappers = cad_kernel::mtext::MTextStackMappers {
            superscript: crate::map_unicode_superscript,
            subscript: crate::map_unicode_subscript,
        };
        cad_kernel::mtext::parse_mtext_spans_with_mappers(
            &with_rebar,
            font_name,
            Some(self.legacy_encoding),
            mappers,
            |piece, eff_font| self.decode_text(piece, eff_font),
        )
    }

    pub fn plain_mtext(doc: &acadrust::entities::mtext_format::MTextDocument) -> String {
        cad_kernel::mtext::plain_mtext(doc)
    }

    /// Decode text stored in an entity with the syntax AutoCAD itself applies to that host.
    pub fn decode_host_text(&self, raw: &str, font_name: &str, syntax: HostTextSyntax) -> String {
        match syntax {
            HostTextSyntax::MText => self.strip_mtext(raw, font_name),
            HostTextSyntax::SingleLine => self.decode_text(raw, font_name),
        }
    }

    /// Resolve an entity's extension dictionary (`xdictionary -> ACAD_FIELD`) evaluated text if present.
    ///
    /// The evaluated value is decoded with the host entity's `syntax`, never guessed
    /// from its content: a FileName field in a single-line TEXT/ATTRIB returns a literal
    /// `C:\Projects\…` path whose `\P` is not a paragraph break.
    pub fn resolve_entity_field_text(
        &self,
        doc: &CadDocument,
        xdict: Option<Handle>,
        font_name: &str,
        syntax: HostTextSyntax,
    ) -> Option<String> {
        let raw = Self::entity_field_value(doc, xdict)?;
        let cleaned = self.decode_host_text(&raw, font_name, syntax);
        let trimmed = cleaned.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    fn entity_field_value(doc: &CadDocument, xdict: Option<Handle>) -> Option<String> {
        let xd_h = xdict.filter(|h| !h.is_null())?;
        let ObjectType::Dictionary(xd) = doc.objects.get(&xd_h)? else {
            return None;
        };
        let field_h = xd.get("ACAD_FIELD")?;
        // O(1) live DIESEL/AcVar/AcExpr evaluation for this exact field handle (overrides stale "####" cache).
        let target_field_h = match doc.objects.get(&field_h) {
            Some(ObjectType::Dictionary(fd)) => {
                fd.get("TEXT").or_else(|| fd.values().next()).unwrap_or(field_h)
            }
            _ => field_h,
        };
        let raw = crate::host_evaluate_field_handle(doc, target_field_h, xd.owner)
            .filter(|s| {
                let t = s.trim();
                !t.is_empty() && t != "####"
            })
            .unwrap_or_else(|| resolve_field_handle_recursive(doc, field_h, 0));
        if raw.trim().is_empty() {
            return None;
        }
        Some(raw)
    }

    /// The embedded MTEXT already lives in the INSERT's parent coordinates. Only
    /// legacy flag-only records need an anchor and baseline reconstructed from OCS:
    /// see [`flag_only_attrib_placement`] for how the ATTRIB justification maps
    /// onto the MTEXT attachment.
    pub fn attrib_mtext(
        &self,
        doc: &CadDocument,
        att: &AttributeEntity,
        font_name: &str,
    ) -> Option<acadrust::entities::MText> {
        if HostTextSyntax::of_attrib(att) != HostTextSyntax::MText {
            return None;
        }
        let mut m = if let Some(embedded) = att.embedded_mtext.as_deref() {
            embedded.clone()
        } else {
            let mut m = acadrust::entities::MText::new();
            m.style.clone_from(&att.text_style);
            m.height = att.height;
            m.rotation = cad_kernel::effective_text_rotation_wcs_rad(
                &cad_kernel::KernelMat2D::identity(), att.normal, att.rotation,
            );
            let (attachment, (x, y)) = flag_only_attrib_placement(att, m.rotation);
            m.attachment_point = attachment;
            // Like the single-line value, only `\P` breaks a line: no wrapping box.
            m.rectangle_width = 0.0;
            m.insertion_point = acadrust::Vector3::new(x, y, 0.);
            m
        };
        // Keep the raw field for layout: reparsing the decoded text would turn
        // escaped literals back into MTEXT controls. A stale cache must not win.
        m.common.handle = att.common.handle;
        m.common.xdictionary_handle = None;
        if let Some(raw) = Self::entity_field_value(doc, att.common.xdictionary_handle) {
            let plain = self.strip_mtext(&raw, font_name);
            if !matches!(plain.trim(), "" | "####") {
                m.value = raw;
                return Some(m);
            }
        }
        // Same emptiness test as `extract_attrib_text`: an embedded value of bare
        // control codes (`{}`, `\P`) draws nothing, so labels and layout both
        // fall back to the host value instead of disagreeing.
        if self.strip_mtext(&m.value, embedded_mtext_font(doc, &m, font_name)).trim().is_empty() {
            m.value.clone_from(&att.value);
        }
        Some(m)
    }

    /// Authoritative `AttributeEntity` text extractor (`V6-17`):
    /// 1. `xdictionary -> ACAD_FIELD` dynamic field value (if cached & non-empty)
    /// 2. R2018+ `att.embedded_mtext` (full multiline MTEXT payload, parsed via `strip_mtext`)
    /// 3. Multiline `att.value` (`is_multiline`) via `strip_mtext`
    /// 4. Plain single-line `att.value` via `decode_text`: AutoCAD decodes only `%%x`,
    ///    `\U+` and `\M+` there, so a literal `\P` (e.g. a Windows path) is kept verbatim.
    pub fn extract_attrib_text(
        &self,
        doc: &CadDocument,
        att: &AttributeEntity,
        font_name: &str,
    ) -> String {
        let syntax = HostTextSyntax::of_attrib(att);
        if let Some(fld) =
            self.resolve_entity_field_text(doc, att.common.xdictionary_handle, font_name, syntax)
        {
            if !fld.is_empty() && fld != "####" {
                return fld;
            }
        }
        if let Some(mt) = att.embedded_mtext.as_deref() {
            if !mt.value.trim().is_empty() {
                let s = self.strip_mtext(&mt.value, embedded_mtext_font(doc, mt, font_name));
                if !s.trim().is_empty() {
                    return s.trim().to_string();
                }
            }
        }
        if syntax == HostTextSyntax::MText {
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
        let syntax = HostTextSyntax::of_attdef(ad);
        if let Some(fld) =
            self.resolve_entity_field_text(doc, ad.common.xdictionary_handle, font_name, syntax)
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
        if syntax == HostTextSyntax::MText {
            let s = self.strip_mtext(raw_fallback, font_name);
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
        self.decode_text(raw_fallback, font_name).trim().to_string()
    }
}

fn resolve_field_handle_recursive(doc: &CadDocument, handle: Handle, depth: usize) -> String {
    let mut visited = std::collections::HashSet::new();
    resolve_field_handle_recursive_inner(doc, handle, depth, &mut visited)
}

fn resolve_field_handle_recursive_inner(
    doc: &CadDocument,
    handle: Handle,
    depth: usize,
    visited: &mut std::collections::HashSet<Handle>,
) -> String {
    if depth > 8 || handle.is_null() || !visited.insert(handle) {
        return String::new();
    }
    let res = match doc.objects.get(&handle) {
        Some(ObjectType::Field(_)) | Some(ObjectType::FieldList(_)) => {
            crate::text_decode::resolve_field_object_raw_text(doc, handle, depth)
        }
        Some(ObjectType::Dictionary(d)) => {
            if let Some(fh) = d.get("TEXT") {
                resolve_field_handle_recursive_inner(doc, fh, depth + 1, visited)
            } else {
                let mut found = String::new();
                for (_, fh) in &d.entries {
                    let piece =
                        resolve_field_handle_recursive_inner(doc, *fh, depth + 1, visited);
                    if !piece.is_empty() {
                        found = piece;
                        break;
                    }
                }
                found
            }
        }
        _ => String::new(),
    };
    visited.remove(&handle);
    res
}

/// Normalize lowercase `\m+N` / `\u+` escapes to uppercase via `cad_kernel::mtext`.
fn decode_mif_and_unicode_escapes(s: &str, legacy_encoding: LegacyEncoding) -> String {
    cad_kernel::mtext::decode_mif_and_unicode_escapes(s, legacy_encoding)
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
    let (text, undecodable) = decode_text_codes(&s, code_page, legacy_encoding, 'Ø');
    (text, undecodable, rebar_inferred)
}

fn decode_text_codes(
    s: &str,
    code_page: &str,
    legacy_encoding: LegacyEncoding,
    diameter: char,
) -> (String, usize) {
    let (after_pct, undecodable) = crate::text_decode::decode_percent_with_diameter(s, code_page, diameter);
    let after_esc = decode_mif_and_unicode_escapes(&after_pct, legacy_encoding);
    (crate::strip_control_chars_c0_c1(after_esc), undecodable)
}

/// Deterministic single-pass MTEXT pre-adapter delegated to `cad_kernel::mtext`.
#[allow(dead_code)]
pub fn preprocess_mtext_for_acadrust(raw: &str, legacy_encoding: LegacyEncoding) -> String {
    cad_kernel::mtext::preprocess_mtext_for_acadrust(raw, legacy_encoding)
}

/// The font an embedded MTEXT is decoded with: its own style's, else the host's.
fn embedded_mtext_font<'a>(doc: &'a CadDocument, mt: &acadrust::entities::MText, host: &'a str) -> &'a str {
    doc.text_styles
        .get(&mt.style)
        .map(|s| s.font_file.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(host)
}

/// MTEXT attachment and WCS insertion point for a multiline ATTRIB that has no
/// embedded MTEXT, so that its first line sits where the single-line ATTRIB
/// would put it.
///
/// The column follows the horizontal justification (Aligned/Fit run from the
/// insertion point, so they are left; Middle is centred both ways). Top, Middle
/// and Bottom map to the MTEXT row of the same name. MTEXT has no baseline
/// row: a Baseline ATTRIB hangs from the top row with the anchor raised by the
/// first line's baseline offset (one text height under the default line
/// spacing a fresh MTEXT gets), so the first baseline stays on the anchor and
/// further lines run downward, as in AutoCAD.
fn flag_only_attrib_placement(
    att: &AttributeEntity,
    rotation_wcs: f64,
) -> (acadrust::entities::AttachmentPoint, (f64, f64)) {
    use acadrust::entities::{AttachmentPoint as A, HorizontalAlignment as H, VerticalAlignment as V};
    let (x, y) = crate::geometry_core::attrib_anchor_xy(att);
    let (col, middle): (i16, bool) = match att.horizontal_alignment {
        H::Center => (1, false),
        H::Right => (2, false),
        H::Middle => (1, true),
        H::Left | H::Aligned | H::Fit => (0, false),
    };
    let (row, baseline) = match att.vertical_alignment {
        _ if middle => (1, false),
        V::Top => (0, false),
        V::Middle => (1, false),
        V::Bottom => (2, false),
        V::Baseline => (0, true),
    };
    let attachment = A::from(row * 3 + col + 1);
    if !baseline {
        return (attachment, (x, y));
    }
    let rise = acadrust::entities::mtext_format::MTextLineSpacing::Default.baseline_offset(att.height);
    let (s, c) = rotation_wcs.sin_cos();
    (attachment, (x - rise * s, y + rise * c))
}

#[cfg(test)]
mod host_text_syntax_tests {
    use super::*;
    use acadrust::objects::{Dictionary, Field};

    /// Literal backslashes AutoCAD keeps verbatim in single-line text: `\P`, `\n`, a
    /// `{\` brace and an unterminated `\A`-style code.
    const PATH: &str = r"D:\Projects\P001\new\Asm{\x}\A1.dwg";

    fn ctx(doc: &CadDocument) -> Arc<DocDecodeCtx> {
        DocDecodeCtx::from_doc(doc, None)
    }

    /// Attach an `ACAD_FIELD` whose cached value is `value` and return the xdictionary.
    fn field_xdict(doc: &mut CadDocument, value: &str) -> Handle {
        let field_h = doc.allocate_handle();
        let xdict_h = doc.allocate_handle();
        let mut field = Field::default();
        field.handle = field_h;
        field.owner = xdict_h;
        field.evaluator_id = "AcVar".into();
        field.code = r"%<\AcVar Filename>%".into();
        field.value_string = value.into();
        doc.objects.insert(field_h, ObjectType::Field(Box::new(field)));
        let mut xdict = Dictionary::new();
        xdict.handle = xdict_h;
        xdict.entries.push(("ACAD_FIELD".into(), field_h));
        doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));
        xdict_h
    }

    #[test]
    fn single_line_attrib_keeps_literal_backslashes_like_text() {
        let doc = CadDocument::new();
        let c = ctx(&doc);
        let att = AttributeEntity::new("PATH".into(), PATH.into());
        assert_eq!(HostTextSyntax::of_attrib(&att), HostTextSyntax::SingleLine);
        let got = c.extract_attrib_text(&doc, &att, "");
        assert_eq!(got, c.decode_text(PATH, "").trim(), "ATTRIB must decode like TEXT");
        assert_eq!(got, PATH);
    }

    #[test]
    fn single_line_attrib_still_decodes_single_line_escapes() {
        let doc = CadDocument::new();
        let c = ctx(&doc);
        let att = AttributeEntity::new("D".into(), r"%%c70\U+00B1\P".into());
        assert_eq!(c.extract_attrib_text(&doc, &att, ""), "Ø70±\\P");
    }

    #[test]
    fn multiline_attrib_and_attdef_still_parse_mtext_codes() {
        let doc = CadDocument::new();
        let c = ctx(&doc);
        let mut att = AttributeEntity::new("NOTE".into(), r"{\fSimHei;LINE1}\PLINE2".into());
        att.is_multiline = true;
        assert_eq!(HostTextSyntax::of_attrib(&att), HostTextSyntax::MText);
        assert_eq!(c.extract_attrib_text(&doc, &att, ""), "LINE1\nLINE2");

        let mut ad = AttributeDefinition::new("NOTE".into(), String::new(), att.value.clone());
        ad.is_multiline = true;
        assert_eq!(c.extract_attdef_text(&doc, &ad, "", &ad.default_value), "LINE1\nLINE2");
    }

    #[test]
    fn single_line_attdef_keeps_literal_backslashes() {
        let doc = CadDocument::new();
        let c = ctx(&doc);
        let ad = AttributeDefinition::new("PATH".into(), String::new(), PATH.into());
        assert_eq!(HostTextSyntax::of_attdef(&ad), HostTextSyntax::SingleLine);
        assert_eq!(c.extract_attdef_text(&doc, &ad, "", &ad.default_value), PATH);
    }

    #[test]
    fn multiline_attrib_keeps_field_precedence_and_embedded_formatting() {
        let mut doc = CadDocument::new();
        let good = field_xdict(&mut doc, r"A\PB");
        let stale = field_xdict(&mut doc, "####");
        let mut att = AttributeEntity::simple("NOTE", "first");
        let mut m = acadrust::entities::MText::new();
        m.value = r"first\P{\C1;second}".into();
        att.embedded_mtext = Some(Box::new(m));
        let c = ctx(&doc);
        for (dict, expected) in [(good, r"A\PB"), (stale, r"first\P{\C1;second}")] {
            att.common.xdictionary_handle = Some(dict);
            let note = c.attrib_mtext(&doc, &att, "").unwrap();
            assert_eq!(note.value, expected);
            assert_eq!(c.strip_mtext(&note.value, ""), c.extract_attrib_text(&doc, &att, ""));
        }
    }

    #[test]
    fn flag_only_placement_maps_justification_to_attachment() {
        use acadrust::entities::{AttachmentPoint as A, HorizontalAlignment as H, VerticalAlignment as V};
        let mut att = AttributeEntity::simple("NOTE", "A");
        att.height = 2.;
        att.insertion_point = acadrust::Vector3::new(5., 7., 0.);
        att.alignment_point = acadrust::Vector3::new(9., 3., 0.);
        let close = |(x, y): (f64, f64), (ex, ey): (f64, f64)| (x - ex).abs() < 1e-12 && (y - ey).abs() < 1e-12;
        // Baseline: top row, anchor raised one text height along the text's up direction.
        let (a, p) = flag_only_attrib_placement(&att, 0.);
        assert!(a == A::TopLeft && close(p, (5., 9.)), "{a:?} {p:?}");
        let (a, p) = flag_only_attrib_placement(&att, std::f64::consts::FRAC_PI_2);
        assert!(a == A::TopLeft && close(p, (3., 7.)), "{a:?} {p:?}");
        for (h, v, want) in [
            (H::Center, V::Middle, A::MiddleCenter),
            (H::Middle, V::Baseline, A::MiddleCenter),
            (H::Right, V::Top, A::TopRight),
            (H::Left, V::Bottom, A::BottomLeft),
            (H::Center, V::Bottom, A::BottomCenter),
        ] {
            att.horizontal_alignment = h;
            att.vertical_alignment = v;
            let (a, p) = flag_only_attrib_placement(&att, 0.);
            assert!(a == want && close(p, (9., 3.)), "{h:?}/{v:?}: {a:?} {p:?}");
        }
        // Aligned/Fit run from the insertion point, so they keep the Baseline-left placement.
        att.horizontal_alignment = H::Fit;
        att.vertical_alignment = V::Baseline;
        let (a, p) = flag_only_attrib_placement(&att, 0.);
        assert!(a == A::TopLeft && close(p, (5., 9.)), "{a:?} {p:?}");
    }

    #[test]
    fn control_code_only_embedded_value_falls_back_like_the_labels() {
        let doc = CadDocument::new();
        let c = ctx(&doc);
        for empty in ["{}", r"\P", r"{\C1;}\P"] {
            let mut att = AttributeEntity::simple("NOTE", "HOST");
            let mut m = acadrust::entities::MText::new();
            m.value = empty.into();
            att.embedded_mtext = Some(Box::new(m));
            let note = c.attrib_mtext(&doc, &att, "").unwrap();
            assert_eq!(note.value, "HOST", "{empty:?}");
            assert_eq!(c.strip_mtext(&note.value, "").trim(), c.extract_attrib_text(&doc, &att, ""));
        }
        // A real embedded value still wins over the host value.
        let mut att = AttributeEntity::simple("NOTE", "HOST");
        let mut m = acadrust::entities::MText::new();
        m.value = r"{\C1;X}".into();
        att.embedded_mtext = Some(Box::new(m));
        assert_eq!(c.attrib_mtext(&doc, &att, "").unwrap().value, r"{\C1;X}");
    }

    #[test]
    fn field_value_is_decoded_with_the_host_syntax() {
        let mut doc = CadDocument::new();
        let path_xd = field_xdict(&mut doc, PATH);
        let mtext_xd = field_xdict(&mut doc, r"A\PB");
        let c = ctx(&doc);
        let single =
            c.resolve_entity_field_text(&doc, Some(path_xd), "", HostTextSyntax::SingleLine);
        assert_eq!(single.as_deref(), Some(PATH), "FileName field in TEXT/ATTRIB is literal");
        let mtext =
            c.resolve_entity_field_text(&doc, Some(mtext_xd), "", HostTextSyntax::MText);
        assert_eq!(mtext.as_deref(), Some("A\nB"), "an MTEXT host still breaks paragraphs");

        let mut att = AttributeEntity::new("FILE".into(), "####".into());
        att.common.xdictionary_handle = Some(path_xd);
        assert_eq!(c.extract_attrib_text(&doc, &att, ""), PATH);
    }
}
