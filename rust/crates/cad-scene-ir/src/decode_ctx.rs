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

/// The ATTRIB an ATTDEF draws as, showing `value` (see [`crate::scene_ir::attdef_value`]).
/// It keeps the ATTDEF's handle and extension dictionary, so a multiline one resolves
/// its field and identity through [`DocDecodeCtx::attrib_mtext`] exactly as render,
/// scene IR, query and extents each expect.
pub fn attdef_as_attrib(def: &AttributeDefinition, value: &str) -> AttributeEntity {
    let mut att = AttributeEntity::from_definition(def, Some(value.to_owned()));
    att.common.handle = def.common.handle;
    att.common.xdictionary_handle = def.common.xdictionary_handle;
    att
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
        Self::from_doc_with_shx_dir(doc, source_path, None)
    }

    /// Use the drawing's own fonts and the optional search directory of this render.
    pub fn from_doc_with_shx_dir(
        doc: &CadDocument,
        source_path: Option<&Path>,
        shx_dir: Option<&Path>,
    ) -> Arc<Self> {
        let shx_registry = crate::shx_font::cached_shx_registry_for_drawing(shx_dir, source_path);
        Self::from_doc_with_shx_registry(doc, source_path, shx_registry)
    }

    /// Build a decode context using a caller-supplied [`ShxFontRegistry`] snapshot so cache
    /// keying and measurement share the exact same `Arc` without a second registry lookup.
    pub fn from_doc_with_shx_registry(
        doc: &CadDocument,
        source_path: Option<&Path>,
        shx_registry: Arc<ShxFontRegistry>,
    ) -> Arc<Self> {
        let code_page_name = doc.header.code_page.trim().to_string();
        let legacy_encoding = encoding_from_code_page(&code_page_name)
            .unwrap_or_else(|| LegacyEncoding::from(encoding_rs::WINDOWS_1252));
        // Big fonts number their glyphs in the drawing's code page (#1758).
        let shx_registry = ShxFontRegistry::for_code_page(&shx_registry, &code_page_name);
        let doc_dir = source_path
            .and_then(parent_dir_or_dot)
            .map(Path::to_path_buf);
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

    /// Keep this document's code page and folder, but measure and stroke SHX glyphs from
    /// `shx_registry`: an XREF painted inside a host reads the host's font search path.
    pub fn with_shx_registry(&self, shx_registry: Arc<ShxFontRegistry>) -> Arc<Self> {
        Arc::new(Self {
            code_page_name: self.code_page_name.clone(),
            legacy_encoding: self.legacy_encoding,
            doc_dir: self.doc_dir.clone(),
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
        let shx_registry =
            ShxFontRegistry::for_code_page(&ShxFontRegistry::global_snapshot(), &code_page_name);
        Arc::new(Self {
            code_page_name,
            legacy_encoding,
            doc_dir: None,
            shx_registry,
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
        self.decode_text_stages(raw, font_name, LegacyEscapes::Decode)
    }

    /// [`Self::decode_text`] for one span of a parsed MTEXT, whose `\U+` / `\M+` escapes the MTEXT
    /// tokenizer has already decoded: a backslash left in the span is a literal (`\\`) and the
    /// text after it must not be decoded a second time (#1032).
    pub fn decode_mtext_span(&self, raw: &str, font_name: &str) -> String {
        self.decode_text_stages(raw, font_name, LegacyEscapes::AlreadyDecoded)
    }

    fn decode_text_stages(&self, raw: &str, font_name: &str, escapes: LegacyEscapes) -> String {
        if raw.is_empty() {
            return String::new();
        }
        let (decoded, undecodable, rebar_inferred) = decode_cad_text_stages(
            raw,
            font_name,
            &self.code_page_name,
            self.legacy_encoding,
            Some(&self.shx_registry),
            escapes,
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
        let (text, undecodable) = decode_text_codes(
            raw,
            &self.code_page_name,
            self.legacy_encoding,
            '⌀',
            LegacyEscapes::Decode,
        );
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
            |piece, eff_font| self.decode_mtext_span(piece, eff_font),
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
        // O(1) live DIESEL/AcVar/AcExpr evaluation for this exact field handle; `select_field_text`
        // decides when it overrides the cache (always for context fields, only an empty or
        // `####` cache for table formulas).
        let target_field_h = match doc.objects.get(&field_h) {
            Some(ObjectType::Dictionary(fd)) => {
                fd.get("TEXT").or_else(|| fd.values().next()).unwrap_or(field_h)
            }
            _ => field_h,
        };
        let raw = select_field_text(
            field_tree_has_evaluator(doc, target_field_h, ACEXPR_EVALUATOR),
            || crate::host_evaluate_field_handle(doc, target_field_h, xd.owner),
            || resolve_field_handle_recursive(doc, field_h, 0),
        );
        if raw.trim().is_empty() {
            return None;
        }
        Some(raw)
    }

    /// The embedded MTEXT already lives in the INSERT's parent coordinates. Only
    /// legacy flag-only records need an anchor and baseline reconstructed from OCS.
    pub fn attrib_mtext(
        &self,
        doc: &CadDocument,
        att: &AttributeEntity,
        font_name: &str,
    ) -> Option<acadrust::entities::MText> {
        if HostTextSyntax::of_attrib(att) != HostTextSyntax::MText {
            return None;
        }
        let flag_only = att.embedded_mtext.is_none();
        let mut m = if let Some(embedded) = att.embedded_mtext.as_deref() {
            embedded.clone()
        } else {
            // AutoCAD offers no Aligned/Fit for multiline attributes. Such a
            // record keeps the single-line text stretched between its two points.
            use acadrust::entities::HorizontalAlignment as H;
            if matches!(att.horizontal_alignment, H::Aligned | H::Fit) {
                return None;
            }
            Self::flag_only_attrib_mtext(att)
        };
        // Keep the raw field for layout: reparsing the decoded text would turn
        // escaped literals back into MTEXT controls. A stale cache must not win.
        m.common.handle = att.common.handle;
        m.common.xdictionary_handle = None;
        let field = Self::entity_field_value(doc, att.common.xdictionary_handle)
            .filter(|raw| !matches!(self.strip_mtext(raw, font_name).trim(), "" | "####"));
        if let Some(raw) = field {
            m.value = raw;
        } else if self.strip_mtext(&m.value, embedded_mtext_font(doc, &m, font_name)).trim().is_empty() {
            // Same emptiness test as `extract_attrib_text`: an embedded value of bare
            // control codes (`{}`, `\P`) draws nothing, so labels and layout both
            // fall back to the host value instead of disagreeing.
            m.value.clone_from(&att.value);
        }
        // MTEXT has no entity width factor: the ATTRIB's own one (which wins over
        // its style's, as for the single-line text) becomes the opening `\W`.
        if flag_only {
            if let Some(wf) = Self::flag_only_width_factor(doc, att) {
                m.value.insert_str(0, &format!("\\W{wf};"));
            }
        }
        Some(m)
    }

    /// The `\W` a flag-only multiline ATTRIB opens with, or `None` when its
    /// MTEXT frame already lays out at that width. Resolved and clamped by the
    /// rule of the single-line text ([`crate::text_decode::resolve_wf_h`]), so
    /// an out-of-range factor is no wider or narrower than that text would be;
    /// the MTEXT base is what the layout resolves for the same style.
    fn flag_only_width_factor(doc: &CadDocument, att: &AttributeEntity) -> Option<f64> {
        use crate::mtext_layout::MTEXT_DEFAULT_WIDTH;
        use crate::text_decode::{entity_text_style_name, resolve_wf_h, text_style_wf_h};
        let style = doc.text_styles.get(entity_text_style_name(&att.text_style)).map(text_style_wf_h);
        let (own, _) = resolve_wf_h(style, Some(att.width_factor), att.height, MTEXT_DEFAULT_WIDTH);
        let (base, _) = resolve_wf_h(style, None, att.height, MTEXT_DEFAULT_WIDTH);
        (own != base).then_some(own)
    }

    /// The MTEXT frame of a flag-only multiline ATTRIB (no embedded MTEXT): the
    /// single-line layout it stands for, read through the same readable baseline
    /// as [`crate::geometry_core::attrib_visual_corners_2d_with_font`]. So no
    /// wrapping box (`MText::new` defaults to a 10-unit one), the baseline turned
    /// readable under a mirroring OCS with the justification swapped to match,
    /// and the first baseline where the single-line text puts it.
    fn flag_only_attrib_mtext(att: &AttributeEntity) -> acadrust::entities::MText {
        use acadrust::entities::AttachmentPoint as A;
        let (x, y) = crate::geometry_core::attrib_anchor_xy(att);
        let justification =
            crate::geometry_core::attrib_justification(att.horizontal_alignment, att.vertical_alignment);
        let (align_x, align_y) = (justification.align_x, justification.align_y);
        let baseline = cad_kernel::ReadableTextBaseline::of_ocs(att.normal, att.rotation);
        let align_x = baseline.align_x(align_x);
        let mut m = acadrust::entities::MText::new();
        m.rectangle_width = 0.0;
        m.attachment_point = if align_x >= 1.0 {
            A::TopRight
        } else if align_x > 0.0 {
            A::TopCenter
        } else {
            A::TopLeft
        };
        m.style.clone_from(&att.text_style);
        m.height = att.height;
        m.rotation = baseline.rotation_rad();
        // `Top*` hangs the first baseline one line height below the insertion
        // point (single spacing); the single-line anchor already sits `align_y`
        // of that height above its baseline. Glyph up is the baseline's left normal.
        let lift = (1.0 - align_y) * att.height.abs();
        let (c, s) = baseline.dir;
        m.insertion_point = acadrust::Vector3::new(x - lift * s, y + lift * c, 0.);
        m
    }

    /// Where a multiline ATTRIB is anchored: an embedded MTEXT's own insertion
    /// point, else the justification point of the single-line text it stands
    /// for. The flag-only frame from [`Self::attrib_mtext`] moves its insertion
    /// point to lay out the first row, so that point is never the anchor.
    pub fn attrib_mtext_anchor_xy(att: &AttributeEntity, m: &acadrust::entities::MText) -> (f64, f64) {
        if att.embedded_mtext.is_some() {
            (m.insertion_point.x, m.insertion_point.y)
        } else {
            crate::geometry_core::attrib_anchor_xy(att)
        }
    }

    /// Text of the FIELD `field_h` that an `ACAD_TABLE` `host` links from one of its cells.
    ///
    /// The live evaluation is chosen against `cached` (the cell's own decoded cache) by
    /// the same `select_field_text` rule [`Self::resolve_entity_field_text`] applies to
    /// TEXT/MTEXT/ATTRIB fields: a context field's live value wins, while a table formula
    /// (`AcExpr`) only repairs an empty or `####` cache. `acadrust::fields::eval_template`
    /// returns unescaped text when `host` is `EntityType::Table`, so decode it with
    /// `decode_text` (not `strip_mtext`) to preserve literal Windows paths like `\N` / `\P`.
    pub fn resolve_table_field_text(
        &self,
        doc: &CadDocument,
        field_h: Handle,
        host: Handle,
        cached: impl FnOnce() -> String,
    ) -> String {
        select_field_text(
            field_tree_has_evaluator(doc, field_h, ACEXPR_EVALUATOR),
            || {
                crate::host_evaluate_field_handle(doc, field_h, host)
                    .map(|raw| self.decode_text(&raw, "").trim().to_string())
            },
            cached,
        )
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

/// Evaluator id AutoCAD gives a table formula field (`\AcExpr (Sum(I3:I8))`).
const ACEXPR_EVALUATOR: &str = "AcExpr";

/// A field text is usable when it is neither empty nor AutoCAD's `####` error mark.
fn usable_field_text(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t != "####"
}

/// Choose between a field's live evaluation and the text AutoCAD cached for it.
///
/// Live evaluation wins for context fields (date, file name, sheet set, DIESEL) whose
/// cache freezes the moment of the last save. A table formula (`AcExpr`) is a pure
/// function of the drawing's own cells, and AutoCAD cached its result with the cells'
/// number formats (currency, thousands separators) applied, which the live engine only
/// partly reads: a `$378.00` cell counts as blank and `Sum` comes out `$0.00`. So when
/// the field holds a formula, a usable cache stays authoritative and the live value only
/// repairs an empty or `####` cache. Either way an unusable live value keeps the cache.
fn select_field_text(
    holds_formula: bool,
    live: impl FnOnce() -> Option<String>,
    cached: impl FnOnce() -> String,
) -> String {
    if !holds_formula {
        return live().filter(|s| usable_field_text(s)).unwrap_or_else(cached);
    }
    let cached = cached();
    if usable_field_text(&cached) {
        cached
    } else {
        live().filter(|s| usable_field_text(s)).unwrap_or(cached)
    }
}

/// Whether the field tree under `root` (a FIELD, or an `ACAD_FIELD` dictionary) holds a
/// field evaluated by `evaluator`, following child fields and dictionary entries.
fn field_tree_has_evaluator(doc: &CadDocument, root: Handle, evaluator: &str) -> bool {
    const MAX_FIELD_TREE_NODES: usize = 256;
    let mut stack = vec![root];
    let mut seen = std::collections::HashSet::new();
    while let Some(h) = stack.pop() {
        if h.is_null() || !seen.insert(h) {
            continue;
        }
        if seen.len() > MAX_FIELD_TREE_NODES {
            break;
        }
        let def = doc.fields.get(&h);
        if def.is_some_and(|f| f.evaluator == evaluator) {
            return true;
        }
        let child_list: &[Handle] = match doc.objects.get(&h) {
            Some(ObjectType::Dictionary(d)) => {
                stack.extend(d.entries.iter().map(|(_, fh)| *fh));
                continue;
            }
            Some(ObjectType::Field(f)) if f.evaluator_id == evaluator => return true,
            Some(ObjectType::Field(f)) => &f.child_fields,
            _ if def.is_some() => &[],
            _ => continue,
        };
        if child_list.is_empty() {
            // A FIELD without a child list owns its children by handle.
            stack.extend(doc.fields.values().filter(|c| c.owner == h).map(|c| c.handle));
        } else {
            stack.extend(child_list.iter().copied());
        }
    }
    false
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

/// Whether the `\U+XXXX` / `\M+nXXXX` escapes of a text are still to be decoded.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LegacyEscapes {
    /// A plain string (TEXT, ATTRIB value): it has no escaped backslash, every `\U+` is an escape.
    Decode,
    /// A span of a parsed MTEXT: the MTEXT tokenizer decoded its escapes once, honoring `\\`.
    AlreadyDecoded,
}

/// Full explicit decoder using a supplied `ShxFontRegistry` and `$DWGCODEPAGE` (zero TLS).
///
/// For plain strings. A span of a parsed MTEXT goes through [`decode_mtext_span_with_registry`].
pub fn decode_cad_text_with_registry(
    raw: &str,
    font_name: &str,
    code_page: &str,
    legacy_encoding: LegacyEncoding,
    shx_registry: Option<&ShxFontRegistry>,
) -> (String, usize, bool) {
    decode_cad_text_stages(
        raw,
        font_name,
        code_page,
        legacy_encoding,
        shx_registry,
        LegacyEscapes::Decode,
    )
}

/// [`decode_cad_text_with_registry`] for one span of a parsed MTEXT
/// (`cad_kernel::mtext::parse_mtext_spans_with_mappers`): the MTEXT tokenizer already decoded its
/// `\U+` / `\M+` escapes, so a backslash left in the span is a literal and `C:\\U+0041` stays
/// `C:\U+0041` instead of being decoded again to `C:A` (#1032).
pub fn decode_mtext_span_with_registry(
    raw: &str,
    font_name: &str,
    code_page: &str,
    legacy_encoding: LegacyEncoding,
    shx_registry: Option<&ShxFontRegistry>,
) -> (String, usize, bool) {
    decode_cad_text_stages(
        raw,
        font_name,
        code_page,
        legacy_encoding,
        shx_registry,
        LegacyEscapes::AlreadyDecoded,
    )
}

fn decode_cad_text_stages(
    raw: &str,
    font_name: &str,
    code_page: &str,
    legacy_encoding: LegacyEncoding,
    shx_registry: Option<&ShxFontRegistry>,
    escapes: LegacyEscapes,
) -> (String, usize, bool) {
    if raw.is_empty() {
        return (String::new(), 0, false);
    }
    let (s, rebar_inferred) = apply_private_pua_decoder(raw, font_name, shx_registry);
    let (text, undecodable) = decode_text_codes(&s, code_page, legacy_encoding, 'Ø', escapes);
    (text, undecodable, rebar_inferred)
}

fn decode_text_codes(
    s: &str,
    code_page: &str,
    legacy_encoding: LegacyEncoding,
    diameter: char,
    escapes: LegacyEscapes,
) -> (String, usize) {
    let (after_pct, undecodable) = crate::text_decode::decode_percent_with_diameter(s, code_page, diameter);
    let after_esc = match escapes {
        LegacyEscapes::Decode => decode_mif_and_unicode_escapes(&after_pct, legacy_encoding),
        LegacyEscapes::AlreadyDecoded => after_pct,
    };
    (crate::strip_control_chars_c0_c1(after_esc), undecodable)
}

/// Visible content of a decoded single-line `TEXT` value, or `None` when it draws nothing.
///
/// Whitespace decides only whether the entity is empty. Leading spaces, ASCII or the
/// full-width `U+3000` of a CJK paragraph indent, advance the pen before the first glyph,
/// so they stay in the reported text, its width and its anchoring. Only trailing
/// whitespace is dropped, as on the DIMENSION text path.
pub fn single_line_visible_text(decoded: &str) -> Option<&str> {
    let visible = decoded.trim_end();
    (!visible.is_empty()).then_some(visible)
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

    /// A flag-only record is laid out along its readable baseline. Under normal
    /// `(0, 0, -1)` the true advance runs toward -X, so the rows read toward +X
    /// and a Left record ends at its anchor, which is still its ATTRIB anchor.
    #[test]
    fn flag_only_multiline_attrib_frame_reads_the_readable_baseline() {
        use acadrust::entities::AttachmentPoint;
        use acadrust::types::Vector3;
        let doc = CadDocument::new();
        let c = ctx(&doc);
        let mut att = AttributeEntity::simple("NOTE", r"A\PB");
        att.is_multiline = true;
        att.height = 2.0;
        att.normal = Vector3::new(0., 0., -1.);
        att.insertion_point = Vector3::new(1., 7., 0.);
        let m = c.attrib_mtext(&doc, &att, "").unwrap();
        assert_eq!(m.rotation, 0.0);
        assert_eq!(m.attachment_point, AttachmentPoint::TopRight);
        // The first baseline lands on the anchor: `Top*` hangs it one height lower.
        assert_eq!((m.insertion_point.x, m.insertion_point.y), (-1., 9.));
        assert_eq!(DocDecodeCtx::attrib_mtext_anchor_xy(&att, &m), (-1., 7.));
        assert_eq!(m.value, r"A\PB");

        // The ATTRIB's own width factor; the default one leaves the style's.
        att.width_factor = 0.7;
        let m = c.attrib_mtext(&doc, &att, "").unwrap();
        assert_eq!(m.value, r"\W0.7;A\PB");
        assert_eq!(c.strip_mtext(&m.value, ""), c.extract_attrib_text(&doc, &att, ""));
        // Out of range it is clamped as the single-line text clamps it
        // (`resolve_wf_h`); an unusable one leaves the style's, as there.
        for (wf, want) in [
            (5.0, r"\W2;A\PB"),
            (0.2, r"\W0.3;A\PB"),
            (0.05, r"A\PB"),
            (-0.7, r"A\PB"),
            (f64::NAN, r"A\PB"),
            (1.0, r"A\PB"),
        ] {
            att.width_factor = wf;
            assert_eq!(c.attrib_mtext(&doc, &att, "").unwrap().value, want, "{wf}");
        }
        att.width_factor = 0.7;

        // An embedded MTEXT keeps its own frame, value and anchor.
        let embedded = acadrust::entities::MText::with_value(r"C\PD", Vector3::new(10., 20., 0.));
        att.embedded_mtext = Some(Box::new(embedded.clone()));
        let m = c.attrib_mtext(&doc, &att, "").unwrap();
        assert_eq!(m.value, embedded.value);
        assert_eq!(m.attachment_point, embedded.attachment_point);
        assert_eq!(DocDecodeCtx::attrib_mtext_anchor_xy(&att, &m), (10., 20.));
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

    /// Attach a table-cell style field tree to a new xdictionary: an `ACAD_FIELD`
    /// dictionary whose `TEXT` entry is a `_text` container holding one child field
    /// evaluated by `child_evaluator`, with `cached` as the container's saved value.
    fn container_xdict(doc: &mut CadDocument, child_evaluator: &str, cached: &str) -> Handle {
        let xdict_h = doc.allocate_handle();
        let fdict_h = doc.allocate_handle();
        let container_h = doc.allocate_handle();
        let child_h = doc.allocate_handle();
        let mut child = Field::default();
        child.handle = child_h;
        child.owner = container_h;
        child.evaluator_id = child_evaluator.into();
        child.code = r#"\AcExpr (Sum(I3:I8)) \f "%lu2%pr2%ps[$,]""#.into();
        child.value_string = cached.into();
        doc.objects.insert(child_h, ObjectType::Field(Box::new(child)));
        let mut container = Field::default();
        container.handle = container_h;
        container.owner = fdict_h;
        container.evaluator_id = "_text".into();
        container.code = r"%<\_FldIdx 0>%".into();
        container.value_string = cached.into();
        container.child_fields = vec![child_h];
        doc.objects.insert(container_h, ObjectType::Field(Box::new(container)));
        let mut fdict = Dictionary::new();
        fdict.handle = fdict_h;
        fdict.owner = xdict_h;
        fdict.entries.push(("TEXT".into(), container_h));
        doc.objects.insert(fdict_h, ObjectType::Dictionary(fdict));
        let mut xdict = Dictionary::new();
        xdict.handle = xdict_h;
        xdict.entries.push(("ACAD_FIELD".into(), fdict_h));
        doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));
        xdict_h
    }

    #[test]
    fn formula_cache_outranks_a_conflicting_live_value() {
        // #1324: a `Sum` over currency cells evaluates to `$0.00` live, AutoCAD saved `$3024.00`.
        let got = select_field_text(true, || Some("$0.00".into()), || "$3024.00".into());
        assert_eq!(got, "$3024.00");
    }

    #[test]
    fn formula_live_value_still_repairs_an_unusable_cache() {
        for stale in ["####", "", "   "] {
            let got = select_field_text(true, || Some("$3024.00".into()), || stale.into());
            assert_eq!(got, "$3024.00", "cache {stale:?} must be repaired by the live value");
        }
        let kept = select_field_text(true, || Some("####".into()), || "####".into());
        assert_eq!(kept, "####", "nothing usable on either side keeps the cache");
        let none = select_field_text(true, || None, String::new);
        assert!(none.is_empty());
    }

    #[test]
    fn formula_with_usable_cache_never_evaluates_live() {
        let got = select_field_text(
            true,
            || panic!("a usable formula cache must not run the live engine"),
            || "$8028.00".into(),
        );
        assert_eq!(got, "$8028.00");
    }

    #[test]
    fn context_field_live_value_still_overrides_its_cache() {
        let got = select_field_text(false, || Some("2026-12-31".into()), || "2020-01-01".into());
        assert_eq!(got, "2026-12-31", "a date/file-name field keeps live-first semantics");
        let kept = select_field_text(false, || Some("####".into()), || "2020-01-01".into());
        assert_eq!(kept, "2020-01-01", "an unusable live value keeps the cache");
        let unresolved = select_field_text(false, || None, || "C:\\a.dwg".into());
        assert_eq!(unresolved, "C:\\a.dwg");
    }

    #[test]
    fn field_tree_walk_finds_a_formula_child_but_not_a_context_field() {
        let mut doc = CadDocument::new();
        let formula = container_xdict(&mut doc, "AcExpr", "$3024.00");
        let context = container_xdict(&mut doc, "AcVar", "Sheet1");
        let plain = field_xdict(&mut doc, PATH);
        assert!(field_tree_has_evaluator(&doc, formula, ACEXPR_EVALUATOR));
        assert!(!field_tree_has_evaluator(&doc, context, ACEXPR_EVALUATOR));
        assert!(!field_tree_has_evaluator(&doc, plain, ACEXPR_EVALUATOR));
        assert!(!field_tree_has_evaluator(&doc, Handle::NULL, ACEXPR_EVALUATOR));
    }

    #[test]
    fn field_tree_walk_survives_a_cyclic_child_list() {
        let mut doc = CadDocument::new();
        let a = doc.allocate_handle();
        let b = doc.allocate_handle();
        for (h, kid) in [(a, b), (b, a)] {
            let mut f = Field::default();
            f.handle = h;
            f.evaluator_id = "_text".into();
            f.child_fields = vec![kid];
            doc.objects.insert(h, ObjectType::Field(Box::new(f)));
        }
        assert!(!field_tree_has_evaluator(&doc, a, ACEXPR_EVALUATOR));
    }

    #[test]
    fn formula_host_text_comes_from_the_saved_cache() {
        let mut doc = CadDocument::new();
        let xd = container_xdict(&mut doc, "AcExpr", "$3024.00");
        let c = ctx(&doc);
        let got = c.resolve_entity_field_text(&doc, Some(xd), "", HostTextSyntax::MText);
        assert_eq!(got.as_deref(), Some("$3024.00"));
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
#[cfg(test)]
mod bigfont_code_page_tests {
    use super::DocDecodeCtx;
    use crate::shx_font::ShxFontRegistry;
    use acadrust::CadDocument;
    use std::sync::Arc;

    #[test]
    fn decode_ctx_reads_big_fonts_in_the_drawing_code_page() {
        // #1758: every SHX glyph measured or drawn through the document's context reads
        // big-font codes in its `$DWGCODEPAGE`, not GB18030.
        let base = ShxFontRegistry::global_snapshot();
        for (page, enc) in [
            ("ANSI_950", encoding_rs::BIG5),
            ("ANSI_932", encoding_rs::SHIFT_JIS),
            ("ANSI_949", encoding_rs::EUC_KR),
            ("ANSI_936", encoding_rs::GB18030),
            ("ANSI_1252", encoding_rs::GB18030),
        ] {
            let mut doc = CadDocument::new();
            doc.header.code_page = page.into();
            let ctx = DocDecodeCtx::from_doc_with_shx_registry(&doc, None, Arc::clone(&base));
            assert_eq!(ctx.shx_registry.bigfont_encoding().name(), enc.name(), "{page}");
            let synthetic = DocDecodeCtx::from_code_page(page);
            assert_eq!(synthetic.shx_registry.bigfont_encoding().name(), enc.name(), "{page}");
        }
        let mut doc = CadDocument::new();
        doc.header.code_page = "ANSI_1252".into();
        let western = DocDecodeCtx::from_doc_with_shx_registry(&doc, None, Arc::clone(&base));
        assert!(Arc::ptr_eq(&western.shx_registry, &base), "no layer without a CJK code page");
    }
}

#[cfg(test)]
mod single_line_visible_text_tests {
    use super::single_line_visible_text;

    #[test]
    fn keeps_leading_indent_and_drops_only_trailing_whitespace() {
        assert_eq!(single_line_visible_text("\u{3000}\u{3000}1.标高"), Some("\u{3000}\u{3000}1.标高"));
        assert_eq!(single_line_visible_text("    C30"), Some("    C30"));
        assert_eq!(single_line_visible_text("\tA  B \u{3000}\t"), Some("\tA  B"));
        assert_eq!(single_line_visible_text("A"), Some("A"));
    }

    #[test]
    fn whitespace_only_text_draws_nothing() {
        for blank in ["", " ", "\u{3000}", " \u{3000}\t "] {
            assert_eq!(single_line_visible_text(blank), None, "{blank:?}");
        }
    }
}

#[cfg(test)]
mod field_cache_selection_tests {
    use super::{field_tree_has_evaluator, select_field_text};
    use acadrust::objects::{Field, ObjectType};
    use acadrust::CadDocument;

    #[test]
    fn formula_field_prefers_usable_cache_and_repairs_empty_or_hash_cache() {
        // Usable saved cache stays authoritative over buggy live evaluation (`$0.00`).
        assert_eq!(select_field_text(true, || Some("$0.00".into()), || "$3024.00".into()), "$3024.00");
        // Empty cache or `####` cache falls back to usable live evaluation.
        assert_eq!(select_field_text(true, || Some("$378.00".into()), String::new), "$378.00");
        assert_eq!(select_field_text(true, || Some("$378.00".into()), || "####".into()), "$378.00");
        // Unusable live value keeps original cache rather than inventing text.
        assert_eq!(select_field_text(true, || Some("####".into()), || "####".into()), "####");
        assert_eq!(select_field_text(true, || None, String::new), "");
    }

    #[test]
    fn non_formula_field_stays_live_first_and_keeps_cache_when_live_unusable() {
        assert_eq!(select_field_text(false, || Some("NEW".into()), || "OLD".into()), "NEW");
        assert_eq!(select_field_text(false, || Some("####".into()), || "OLD".into()), "OLD");
        assert_eq!(select_field_text(false, || None, || "LITERAL".into()), "LITERAL");
    }

    #[test]
    fn evaluator_scan_distinguishes_non_acexpr_and_breaks_cycles() {
        let mut doc = CadDocument::new();
        let h1 = doc.allocate_handle();
        let h2 = doc.allocate_handle();
        let mut f1 = Field::default();
        f1.handle = h1;
        f1.evaluator_id = "AcVar".into();
        f1.child_fields.push(h2);
        let mut f2 = Field::default();
        f2.handle = h2;
        f2.evaluator_id = "AcDiesel".into();
        f2.child_fields.push(h1);
        doc.objects.insert(h1, ObjectType::Field(Box::new(f1)));
        doc.objects.insert(h2, ObjectType::Field(Box::new(f2)));
        assert!(!field_tree_has_evaluator(&doc, h1, "AcExpr"));
        assert!(field_tree_has_evaluator(&doc, h1, "AcDiesel"));
        // Exact match only: evaluator prefix/substring must not match "AcExpr".
        let h3 = doc.allocate_handle();
        let mut f3 = Field::default();
        f3.handle = h3;
        f3.evaluator_id = "AcExpr2".into();
        doc.objects.insert(h3, ObjectType::Field(Box::new(f3)));
        assert!(!field_tree_has_evaluator(&doc, h3, "AcExpr"));
        let h4 = doc.allocate_handle();
        let mut f4 = Field::default();
        f4.handle = h4;
        f4.evaluator_id = "AcVar".into();
        let h5 = doc.allocate_handle();
        let mut f5 = Field::default();
        f5.handle = h5;
        f5.evaluator_id = "AcExpr".into();
        f4.child_fields.push(h5);
        doc.objects.insert(h4, ObjectType::Field(Box::new(f4)));
        doc.objects.insert(h5, ObjectType::Field(Box::new(f5)));
        assert!(field_tree_has_evaluator(&doc, h4, "AcExpr"));
    }
}
