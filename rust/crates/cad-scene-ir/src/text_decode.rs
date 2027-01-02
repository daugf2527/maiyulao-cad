use acadrust::entities::{TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, EntityType, Handle};
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::scale_metrics::DynamicFieldItem;
use crate::doc_loader::entity_can_show;
use crate::geometry_core::{compute_smart_bbox_rs, entity_bbox_rotated_indexed_with_layers};
use crate::{LayerState, MAX_BLOCK_DEPTH};

/// Unified MINSERT row/column expansion cap across all extraction, Scene-IR & render pipelines.
pub const MAX_MINSERT_GRID: usize = 200;

/// Normalized scale & unit context computed for a drawing sheet so thresholds scale cleanly
/// from meter/inch layouts to millimeter detail sheets without hardcoded world-unit constants.
///
/// Wraps [`cad_kernel::ScaleContext`] directly so typed [`cad_kernel::CadUnits`],
/// [`cad_kernel::PhysicalMm`], and all scale-adaptive tolerance methods share a single source
/// of truth across `cad-kernel` and `maiyulao-cad`.
#[derive(Debug, Clone, Copy)]
pub struct DrawingScaleContext(pub cad_kernel::ScaleContext);

impl std::ops::Deref for DrawingScaleContext {
    type Target = cad_kernel::ScaleContext;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DrawingScaleContext {
    /// Conversion factor from `$INSUNITS` code to millimeters (`None` for unitless/unknown).
    pub fn insunits_scale_to_mm(code: i16) -> Option<f64> {
        cad_plugin_api::rule_pack::insertion_unit(code).map(|(_, _, m)| m * 1000.0)
    }

    #[inline]
    pub fn into_scale_context(self) -> cad_kernel::ScaleContext {
        self.0
    }

    pub fn from_span_and_texts(
        doc: &CadDocument,
        span_w: f64,
        span_h: f64,
        text_heights: &[f64],
    ) -> Self {
        let insunits_code = doc.header.insertion_units;
        let insunits_to_mm = Self::insunits_scale_to_mm(insunits_code);
        Self(cad_kernel::ScaleContext::new(
            span_w,
            span_h,
            text_heights,
            insunits_code,
            insunits_to_mm,
        ))
    }

    pub fn from_doc_and_ents(
        doc: &CadDocument,
        ents: &[&EntityType],
        layer_states: &HashMap<String, LayerState>,
        blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    ) -> Self {
        let mut boxes: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(ents.len().min(4096));
        for &e in ents {
            if !entity_can_show(e, layer_states) {
                continue;
            }
            if let Some(bb) = entity_bbox_rotated_indexed_with_layers(doc, e, blk_bboxes, Some(layer_states), None, 1.0, 0.0, false) {
                boxes.push(bb);
            }
        }
        struct TextHeightSink {
            text_hs: Vec<f64>,
        }
        /// Sample the glyph height measured on the transformed baseline normal, the same
        /// value scene IR reports, instead of a direction-blind mean scale (#1057).
        fn push_world_text_height(
            out: &mut Vec<f64>,
            mat: &cad_kernel::mat2d::KernelMat2D,
            normal: acadrust::types::Vector3,
            rot: f64,
            h: f64,
        ) {
            if !h.is_finite() || h.abs() <= 1e-6 {
                return;
            }
            let world_h = cad_kernel::mat2d::effective_text_height_wcs(mat, normal, rot, h);
            if world_h.is_finite() && world_h > 0.0 {
                out.push(world_h);
            }
        }
        impl<'a> cad_kernel::expander::SceneSink<'a> for TextHeightSink {
            fn on_entity(
                &mut self,
                visit: &cad_kernel::expander::EntityVisit<'a, '_>,
            ) -> cad_kernel::WalkControl {
                if self.text_hs.len() >= 2048 {
                    return cad_kernel::WalkControl::Stop;
                }
                // (height, OCS normal, baseline angle): MTEXT direction is already WCS.
                let raw = match visit.entity {
                    EntityType::Text(t) => Some((t.height, t.normal, t.rotation)),
                    EntityType::MText(m) => Some((
                        m.height,
                        acadrust::types::Vector3::UNIT_Z,
                        crate::mtext_layout::mtext_rotation(m),
                    )),
                    EntityType::AttributeEntity(a) if !a.flags.invisible => {
                        Some((a.height, a.normal, a.rotation))
                    }
                    _ => None,
                };
                if let Some((h, normal, rot)) = raw {
                    push_world_text_height(&mut self.text_hs, &visit.mat2d, normal, rot, h);
                }
                if self.text_hs.len() >= 2048 {
                    cad_kernel::WalkControl::Stop
                } else {
                    cad_kernel::WalkControl::Continue
                }
            }

            fn on_insert_attrib(&mut self, visit: &cad_kernel::expander::AttribVisit<'a, '_>) {
                if self.text_hs.len() >= 2048 {
                    return;
                }
                let a = visit.attrib;
                let (h, normal, rot) = (a.height, a.normal, a.rotation);
                push_world_text_height(&mut self.text_hs, &visit.mat2d, normal, rot, h);
            }
        }
        let mut sink = TextHeightSink {
            text_hs: Vec::with_capacity(256),
        };
        let mut walker = cad_kernel::expander::SceneWalker::new(cad_kernel::expander::WalkOptions {
            max_depth: MAX_BLOCK_DEPTH,
            max_entities: 200_000,
            max_minsert_dim: 1,
            max_minsert_cells: 1,
            max_block_entities: usize::MAX,
            track_paths: false,
            emit_attribs_on_skip_children: true,
            attribs_after_children: false,
            include_hidden_layers: false,
        });
        let mut hooks = cad_kernel::expander::DefaultWalkHooks;
        walker.walk_entities(
            doc,
            Handle::NULL,
            ents,
            layer_states,
            cad_kernel::transform::Mat4::IDENTITY,
            "Model",
            &mut hooks,
            &mut sink,
        );
        let (sw, sh) = compute_smart_bbox_rs(&boxes)
            .map(|b| ((b.xmax - b.xmin).abs(), (b.ymax - b.ymin).abs()))
            .unwrap_or((100.0, 100.0));
        Self::from_span_and_texts(doc, sw, sh, &sink.text_hs)
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
extern "C" {
    fn malloc_trim(pad: usize) -> i32;
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
static TRIM_IN_PROGRESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Run process-wide glibc `malloc_trim(0)` with lock-free reentrancy suppression so
/// concurrent cache clears or `pool.broadcast` never pile up redundant full-arena scans.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_glibc_nonblocking() {
    use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
    if TRIM_IN_PROGRESS
        .compare_exchange(false, true, Acquire, Relaxed)
        .is_err()
    {
        return;
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TRIM_IN_PROGRESS.store(false, Release);
        }
    }
    let _reset = Reset;
    // SAFETY: `malloc_trim(0)` is a process-wide glibc allocator maintenance routine
    // taking a scalar `usize` pad with no pointer aliasing; guarded above so at most
    // one thread triggers an arena trim at a time.
    unsafe {
        let _ = malloc_trim(0);
    }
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
    // Keep this per-thread so `pool.broadcast` flushes each mimalloc thread-local heap.
    if let Some(collect) = CUSTOM_HEAP_COLLECTOR.get() {
        collect();
        return;
    }
    // Fallback for glibc-backed builds (e.g. PyO3 cdylib on Linux GNU).
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    trim_glibc_nonblocking();
}

// ---------------------------------------------------------------------------
// Text decoding (CAD %%c/%%d/%%p, \U+XXXX, MTEXT formatting strip)
// ---------------------------------------------------------------------------
pub fn cad_text_has_underline(raw: &str) -> bool {
    if raw.is_empty() {
        return false;
    }
    raw.contains("%%u")
        || raw.contains("%%U")
        || raw.contains("\\L")
}

pub fn format_cad_num(v: f64) -> String {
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

pub fn resolve_field_object_text(doc: &CadDocument, h: Handle, depth: usize) -> String {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    resolve_field_object_text_with_ctx(doc, &decode_ctx, h, depth)
}

pub fn resolve_field_object_text_with_ctx(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    h: Handle,
    depth: usize,
) -> String {
    let mut visited = std::collections::HashSet::new();
    resolve_field_object_text_with_ctx_rec(doc, Some(decode_ctx), h, depth, &mut visited)
}

/// Cached FIELD value exactly as stored, without decoding it as MTEXT.
///
/// The caller decodes it once with the syntax of the entity hosting the field: a
/// FileName field in a single-line TEXT/ATTRIB is a literal `C:\Projects\…` path,
/// whereas the same `\P` in an MTEXT host is a paragraph break.
pub(crate) fn resolve_field_object_raw_text(
    doc: &CadDocument,
    h: Handle,
    depth: usize,
) -> String {
    let mut visited = std::collections::HashSet::new();
    resolve_field_object_text_with_ctx_rec(doc, None, h, depth, &mut visited)
}

/// `decode_ctx` set: every cached value is decoded as MTEXT; `None`: values stay raw.
fn resolve_field_object_text_with_ctx_rec(
    doc: &CadDocument,
    decode_ctx: Option<&crate::decode_ctx::DocDecodeCtx>,
    h: Handle,
    depth: usize,
    visited: &mut std::collections::HashSet<Handle>,
) -> String {
    const MAX_FIELD_OBJECT_DEPTH: usize = 64;
    if depth > MAX_FIELD_OBJECT_DEPTH || h.is_null() || !visited.insert(h) {
        return String::new();
    }
    let cached = |raw: &str| match decode_ctx {
        Some(ctx) => ctx.strip_mtext(raw, ""),
        None => raw.to_string(),
    };
    let res = match doc.objects.get(&h) {
        Some(ObjectType::Field(f)) => {
            let s = cached(&f.value_string);
            if !s.is_empty() {
                s
            } else {
                let d = cached(f.value.display());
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

/// Block filter of the raw INSERT listings (`inserts`, `rawEntities`), matching what
/// `block_instance_page` does for placements: a case-insensitive substring of the effective name
/// (a dynamic block's parent, `Window`) or of the raw definition name (`*U48`).
/// `pat_lower` must already be ASCII-lowercased.
pub fn block_name_filter_matches(effective: &str, raw: &str, pat_lower: &str) -> bool {
    effective.to_ascii_lowercase().contains(pat_lower)
        || raw.to_ascii_lowercase().contains(pat_lower)
}

/// Resolve an `INSERT`'s effective block definition name, recovering the parent
/// dynamic block name for anonymous `*U...` instances via `AcDbBlockRepBTag` /
/// `dynamic_definition_for_insert` / `dynamic_block_definition`.
pub fn resolve_effective_block_name_rs(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
) -> (String, bool) {
    resolve_effective_block_name_in(doc, ins, None)
}

/// [`resolve_effective_block_name_rs`] for a caller resolving many INSERTs of `doc`,
/// which passes one [`cad_kernel::DynamicBlockIndex`] of `doc` for all of them.
pub fn resolve_effective_block_name_in(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    index: Option<&cad_kernel::DynamicBlockIndex>,
) -> (String, bool) {
    match cad_kernel::resolve_dynamic_definition(doc, ins, index) {
        Some(definition) => (definition.name.clone(), true),
        None => (ins.block_name.clone(), false),
    }
}

/// The `block` filter of one raw INSERT listing (`inserts`, `rawEntities`), tested
/// as [`block_name_filter_matches`] against [`resolve_effective_block_name_in`].
///
/// It carries one [`cad_kernel::DynamicBlockIndex`] for every INSERT it is asked
/// about: without it, each INSERT that has no extension dictionary of its own walks
/// every object of the drawing, so a listing grows with INSERTs times objects.
/// Build one filter per listing of one unchanged drawing, outside the loop.
pub struct BlockNameFilter {
    pat_lower: String,
    index: cad_kernel::DynamicBlockIndex,
}

impl BlockNameFilter {
    /// A filter for `pat` (any case) whose index fills from the drawing it is first asked about.
    pub fn new(pat: &str) -> Self {
        Self::with_index(pat, cad_kernel::DynamicBlockIndex::default())
    }

    /// A filter for `pat` (any case) answered through `index`, an index of the one
    /// drawing every later [`Self::matches`] call passes.
    pub fn with_index(pat: &str, index: cad_kernel::DynamicBlockIndex) -> Self {
        Self {
            pat_lower: pat.to_ascii_lowercase(),
            index,
        }
    }

    /// Whether `ins` of `doc` passes: its effective (dynamic parent) or raw block name
    /// holds the pattern, case-insensitively.
    pub fn matches(&self, doc: &CadDocument, ins: &acadrust::entities::Insert) -> bool {
        let (effective, _) = resolve_effective_block_name_in(doc, ins, Some(&self.index));
        block_name_filter_matches(&effective, &ins.block_name, &self.pat_lower)
    }
}

pub fn iter_object_entries_deterministic<'a>(
    doc: &'a CadDocument,
) -> Vec<(acadrust::Handle, &'a ObjectType)> {
    let mut pairs: Vec<(acadrust::Handle, &'a ObjectType)> =
        doc.objects.iter().map(|(&h, obj)| (h, obj)).collect();
    pairs.sort_unstable_by_key(|(h, _)| h.value());
    pairs
}

/// Iterate all `doc.objects` in deterministic ascending `Handle` order,
/// avoiding randomized `HashMap` (`RandomState`) iteration order across runs.
pub fn iter_objects_deterministic<'a>(doc: &'a CadDocument) -> Vec<&'a ObjectType> {
    iter_object_entries_deterministic(doc)
        .into_iter()
        .map(|(_, obj)| obj)
        .collect()
}

/// Extract structured `ACAD_FIELD` formula/reference records from `doc.objects`.
pub fn collect_dynamic_fields_rs(doc: &CadDocument) -> Vec<DynamicFieldItem> {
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

/// Text an `ACAD_TABLE` cell shows. `host` is the table's own handle, the host its
/// cell FIELDs are evaluated against.
pub fn resolve_table_cell_text(
    doc: &CadDocument,
    host: Handle,
    cell: &acadrust::entities::TableCell,
) -> String {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    resolve_table_cell_text_with_ctx(doc, &decode_ctx, host, cell)
}

/// Whether `h` names a FIELD, in either the typed field table or the raw objects.
fn is_field_handle(doc: &CadDocument, h: Handle) -> bool {
    !h.is_null()
        && (doc.fields.contains_key(&h)
            || matches!(doc.objects.get(&h), Some(ObjectType::Field(_))))
}

/// [`resolve_table_cell_text`] with a caller-owned decode context.
///
/// A cell content linked to a FIELD, or a legacy cell whose `value_handle` is one, shows
/// that field's live value whenever `DocDecodeCtx::resolve_table_field_text` prefers it
/// to the cached text, the same rule TEXT/MTEXT/ATTRIB fields and
/// `inspect.evaluated_fields` follow.
pub fn resolve_table_cell_text_with_ctx(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    host: Handle,
    cell: &acadrust::entities::TableCell,
) -> String {
    resolve_table_cell_text_inner(doc, decode_ctx, host, cell, true)
}

/// Cached-only text of an `ACAD_TABLE` cell (without live FIELD override), used to deduplicate
/// stale pre-rendered `*T*` block text copies and detect when a `*T*` block is out of date.
pub fn resolve_table_cell_cached_text_with_ctx(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    cell: &acadrust::entities::TableCell,
) -> String {
    resolve_table_cell_text_inner(doc, decode_ctx, Handle::NULL, cell, false)
}

fn resolve_table_cell_text_inner(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    host: Handle,
    cell: &acadrust::entities::TableCell,
    live_fields: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut content_has_field = false;
    for content in &cell.contents {
        let field_h = content.field_handle.filter(|h| !h.is_null());
        let cached = || {
            let piece = decode_ctx.strip_mtext(content.value.display(), "");
            match field_h {
                Some(fh) if piece.is_empty() => {
                    resolve_field_object_text_with_ctx(doc, decode_ctx, fh, 0)
                }
                _ => piece,
            }
        };
        let mut piece = match field_h {
            Some(fh) if live_fields => {
                content_has_field = true;
                decode_ctx.resolve_table_field_text(doc, fh, host, cached)
            }
            Some(_) => {
                content_has_field = true;
                cached()
            }
            None => cached(),
        };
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
    let cached = || match cell.value_handle {
        Some(vh) if parts.is_empty() => resolve_field_object_text_with_ctx(doc, decode_ctx, vh, 0),
        _ => parts.join(" "),
    };
    let text = match cell.value_handle {
        Some(vh) if live_fields && !content_has_field && is_field_handle(doc, vh) => {
            decode_ctx.resolve_table_field_text(doc, vh, host, cached)
        }
        _ => cached(),
    };
    text.replace('\n', " ").trim().to_string()
}

pub enum DwgPercentCodePage {
    SingleByte(&'static encoding_rs::Encoding),
    MultiByte,
}

pub fn resolve_dwg_percent_code_page(code_page: &str) -> DwgPercentCodePage {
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
pub fn decode_dxf_percent_codepoints_cp(s: &str, code_page: &str) -> (String, usize) {
    decode_percent_with_diameter(s, code_page, 'Ø')
}

// The diameter control code has a distinct glyph in a GD&T frame. Select it
// at the token, without replacing literal Ø characters in the same cell.
pub(crate) fn decode_percent_with_diameter(s: &str, code_page: &str, diameter: char) -> (String, usize) {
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
                        out.push(diameter);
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
pub fn strip_control_chars_c0_c1(s: String) -> String {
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

#[allow(dead_code)]
pub fn format_dim_override_text(ov: &str, meas: f64) -> String {
    crate::resolve_dimension_override_text(ov, meas, "")
}

/// Group 11 is optional. An explicit (0, 0) is a valid anchor or second endpoint.
pub(crate) fn text_alignment_point(t: &acadrust::entities::Text) -> Option<acadrust::Vector3> {
    match t.horizontal_alignment {
        TextHorizontalAlignment::Left
            if !matches!(
                t.vertical_alignment,
                TextVerticalAlignment::Top | TextVerticalAlignment::Middle
            ) => None,
        _ => t.alignment_point,
    }
}

pub fn text_anchor_ocs(t: &acadrust::entities::Text) -> (f64, f64) {
    let pt = match t.horizontal_alignment {
        TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => t.insertion_point,
        _ => text_alignment_point(t).unwrap_or(t.insertion_point),
    };
    cad_kernel::ocs_to_wcs_2d(t.normal, pt.x, pt.y, pt.z)
}

pub use cad_kernel::mtext::{map_unicode_subscript, map_unicode_superscript};

/// Build lowercase TextStyle name -> (width_factor, fixed_height) lookup table.
pub fn build_text_style_map(doc: &CadDocument) -> HashMap<String, (f64, f64)> {
    let mut map = HashMap::with_capacity(doc.text_styles.len() + 1);
    for st in doc.text_styles.iter() {
        map.insert(st.name.to_ascii_lowercase(), text_style_wf_h(st));
    }
    alias_empty_text_style_to_standard(&mut map);
    map
}

/// DXF reads an entity whose text style name is empty (group 7 present but
/// blank) as Standard. Lowercase-keyed style lookup tables get an `""` entry
/// carrying Standard's value, so such TEXT/MTEXT/ATTRIB measure and render with
/// the file's Standard instead of the no-style fallback.
pub fn alias_empty_text_style_to_standard<V: Clone>(map: &mut HashMap<String, V>) {
    if let Some(standard) = map.get("standard").cloned() {
        map.entry(String::new()).or_insert(standard);
    }
}

/// The text style table name an entity's style name refers to: DXF reads an
/// empty (or blank) name as Standard. For direct `doc.text_styles` lookups
/// that do not go through a map built with `alias_empty_text_style_to_standard`.
pub fn entity_text_style_name(name: &str) -> &str {
    if name.trim().is_empty() {
        "Standard"
    } else {
        name
    }
}

/// (width factor, fixed height) of a text style. The height is 0 when it is not fixed.
pub fn text_style_wf_h(st: &acadrust::tables::TextStyle) -> (f64, f64) {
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
    (wf, fh)
}

/// Resolve effective (width_factor, height) inheriting from TextStyle when entity uses default/zero.
pub fn resolve_style_wf_h(
    styles: &HashMap<String, (f64, f64)>,
    style_name: &str,
    ent_wf: Option<f64>,
    ent_h: f64,
    default_wf: f64,
) -> (f64, f64) {
    let style = styles.get(&style_name.to_ascii_lowercase()).copied();
    let (wf, h) = resolve_wf_h(style, ent_wf, ent_h, default_wf);
    if h > 0.0 {
        return (wf, h);
    }
    let doc_h = styles
        .get("__doc_textsize__")
        .map(|&(_, dh)| dh)
        .filter(|&dh| dh.is_finite() && dh > 1e-12);
    (wf, doc_h.unwrap_or(0.0))
}

/// [`resolve_style_wf_h`] for a style that is already looked up with [`text_style_wf_h`].
pub fn resolve_wf_h(
    style: Option<(f64, f64)>,
    ent_wf: Option<f64>,
    ent_h: f64,
    default_wf: f64,
) -> (f64, f64) {
    let (st_wf, st_h) = style.unwrap_or((1.0, 0.0));
    let h = if ent_h.is_finite() && ent_h.abs() > 1e-12 {
        ent_h.abs()
    } else if st_h.is_finite() && st_h > 1e-12 {
        st_h
    } else {
        0.0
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
pub use cad_kernel::geom2d::MAX_SAFE_COORD;
pub const DEFAULT_MAX_OLE_BYTES: usize = 64 * 1024 * 1024;

pub use cad_kernel::geom2d::coord_is_valid;

#[inline]
pub fn vec3_is_valid(v: &acadrust::Vector3) -> bool {
    cad_kernel::geom2d::xyz_is_valid(v.x, v.y, v.z)
}

#[inline]
pub fn vec2_is_valid(v: &acadrust::Vector2) -> bool {
    coord_is_valid(v.x) && coord_is_valid(v.y)
}

pub fn entity_has_invalid_coords(e: &EntityType) -> bool {
    // Linear, polyline and conic entities defer to the extractor's own rule so the probe that
    // reports `invalid_coordinates(N)` and the geometry that every scene/render consumer
    // measures can never disagree about one entity (e.g. a `POLYLINE2D` vertex Z, a `LEADER`
    // Z, or a `CIRCLE` center Z that a plan projection multiplies by 0).
    use cad_kernel::entity_geom::{conic as conic_rule, polyline as poly_rule};
    match e {
        EntityType::Line(ln) => !poly_rule::line_is_valid(ln),
        EntityType::Point(p) => !vec3_is_valid(&p.location),
        EntityType::Circle(c) => !conic_rule::circle_is_valid(c),
        EntityType::Arc(a) => !conic_rule::arc_is_valid(a),
        EntityType::Ellipse(el) => !conic_rule::ellipse_is_valid(el),
        EntityType::LwPolyline(lp) => !poly_rule::lwpolyline_is_valid(lp),
        EntityType::Polyline2D(p) => !poly_rule::polyline2d_is_valid(p),
        EntityType::Polyline3D(p) => !poly_rule::polyline3d_is_valid(p),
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
        other if cad_kernel::is_insert(other) => cad_kernel::as_insert(other).is_some_and(|ins| {
            !vec3_is_valid(&ins.insert_point)
                || !coord_is_valid(ins.x_scale())
                || !coord_is_valid(ins.y_scale())
                || !coord_is_valid(ins.z_scale())
        }),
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
        EntityType::Leader(ld) => !poly_rule::leader_is_valid(ld),
        EntityType::Ray(r) => !vec3_is_valid(&r.base_point) || !vec3_is_valid(&r.direction),
        EntityType::XLine(x) => !vec3_is_valid(&x.base_point) || !vec3_is_valid(&x.direction),
        EntityType::Ole2Frame(o) => {
            !vec3_is_valid(&o.upper_left_corner) || !vec3_is_valid(&o.lower_right_corner)
        }
        _ => false,
    }
}

#[cfg(test)]
mod block_name_filter_tests {
    use super::*;
    use acadrust::entities::Insert;
    use acadrust::objects::{BlockEvaluationGraph, Dictionary, DynamicBlockData, DynamicBlockObject};
    use acadrust::tables::BlockRecord;
    use acadrust::types::{DxfVersion, Vector3};
    use acadrust::xdata::{ExtendedDataRecord, XDataValue};

    /// A DWG drawing with `Parent` (a dynamic definition whose graph is found only by
    /// its owner), its evaluated copy `*U1` (linked by the record's own
    /// `AcDbBlockRepBTag`, which the native lookup misses on a DWG record) and the
    /// static `Bench`, with one INSERT of `*U1` and one of `Bench`.
    fn fixture() -> CadDocument {
        let mut doc = CadDocument::new();
        doc.dwg_source_version = Some(DxfVersion::AC1032);
        let mut handles = Vec::new();
        for (name, anonymous) in [("Parent", false), ("*U1", true), ("Bench", false)] {
            let mut record = BlockRecord::new(name);
            record.handle = doc.allocate_handle();
            record.flags.anonymous = anonymous;
            handles.push(record.handle);
            doc.block_records.add(record).expect("add block");
        }
        let (parent, copy) = (handles[0], handles[1]);
        let (root, node) = (doc.allocate_handle(), doc.allocate_handle());
        let mut dict = Dictionary::new();
        dict.handle = root;
        dict.owner = parent;
        dict.add_entry("ACAD_ENHANCEDBLOCK", node);
        doc.objects.insert(root, ObjectType::Dictionary(dict));
        doc.objects.insert(
            node,
            ObjectType::DynamicBlock(DynamicBlockObject {
                handle: node,
                owner: root,
                data: DynamicBlockData::EvaluationGraph(BlockEvaluationGraph::default()),
                ..Default::default()
            }),
        );
        let mut tag = ExtendedDataRecord::new("AcDbBlockRepBTag");
        tag.add_value(XDataValue::Integer16(1));
        tag.add_value(XDataValue::Handle(parent));
        doc.set_object_xdata_record(copy, tag);
        for (name, x) in [("*U1", 0.0), ("Bench", 10.0)] {
            doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::new(x, 0.0, 0.0)))))
                .expect("insert");
        }
        doc
    }

    /// The raw block names of the INSERTs `filter` passes, sorted.
    fn passing(doc: &CadDocument, filter: &BlockNameFilter) -> Vec<String> {
        let mut names: Vec<String> = doc
            .entities()
            .filter_map(cad_kernel::as_insert)
            .filter(|ins| filter.matches(doc, ins))
            .map(|ins| ins.block_name.clone())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn block_filter_finds_the_dynamic_parent_through_its_own_index() {
        let doc = fixture();
        // Positive: the copy passes by its parent's name, in any case, through a fresh
        // index and through one built from this drawing; raw names pass too.
        for pat in ["parent", "PARENT", "Par"] {
            assert_eq!(passing(&doc, &BlockNameFilter::new(pat)), ["*U1"], "{pat}");
        }
        let full = cad_kernel::DynamicBlockIndex::with_owned_dictionaries(doc.owned_dictionaries());
        assert_eq!(passing(&doc, &BlockNameFilter::with_index("parent", full)), ["*U1"]);
        assert_eq!(passing(&doc, &BlockNameFilter::new("*u1")), ["*U1"]);
        assert_eq!(passing(&doc, &BlockNameFilter::new("bench")), ["Bench"]);
        // Extremes: an empty pattern passes every INSERT, an unknown one none.
        assert_eq!(passing(&doc, &BlockNameFilter::new("")), ["*U1", "Bench"]);
        assert!(passing(&doc, &BlockNameFilter::new("window")).is_empty());
    }

    #[test]
    fn block_filter_asks_only_its_index() {
        let doc = fixture();
        // Negative: an index whose owner table lacks Parent proves every INSERT is
        // decided by the filter's one index; a per-INSERT walk over every object (the
        // INSERTs x objects path) would still find the graph and pass the copy.
        let blind = || cad_kernel::DynamicBlockIndex::with_owned_dictionaries(Default::default());
        assert!(passing(&doc, &BlockNameFilter::with_index("parent", blind())).is_empty());
        // Raw names still pass, whatever the index holds.
        assert_eq!(passing(&doc, &BlockNameFilter::with_index("*U1", blind())), ["*U1"]);
        assert_eq!(passing(&doc, &BlockNameFilter::with_index("bench", blind())), ["Bench"]);
    }
}

#[cfg(test)]
mod empty_text_style_tests {
    use super::*;

    #[test]
    fn empty_style_name_resolves_to_the_files_standard() {
        let mut doc = CadDocument::new();
        {
            let st = doc.text_styles.get_mut("Standard").expect("Standard");
            st.width_factor = 0.7;
            st.height = 3.0;
        }
        let map = build_text_style_map(&doc);
        assert_eq!(map.get(""), Some(&(0.7, 3.0)));
        assert_eq!(map.get(""), map.get("standard"));
        assert_eq!(resolve_style_wf_h(&map, "", None, 5.0, 1.0), (0.7, 5.0));
        assert_eq!(
            resolve_style_wf_h(&map, "", None, 5.0, 1.0),
            resolve_style_wf_h(&map, "STANDARD", None, 5.0, 1.0)
        );
    }

    #[test]
    fn empty_style_alias_needs_standard_and_never_overrides() {
        let mut map: HashMap<String, u8> = HashMap::new();
        map.insert("notes".into(), 1);
        alias_empty_text_style_to_standard(&mut map);
        assert!(!map.contains_key(""), "no Standard, no alias");

        map.insert("standard".into(), 2);
        map.insert(String::new(), 9);
        alias_empty_text_style_to_standard(&mut map);
        assert_eq!(map.get(""), Some(&9));
    }

    #[test]
    fn scale_context_counts_off_insert_visible_child_only() {
        use acadrust::entities::{Insert, Line};
        use acadrust::tables::{BlockRecord, Layer};
        use acadrust::types::Vector3;
        let mut doc = CadDocument::new();
        let mut off = Layer::new("INS_OFF");
        off.flags.off = true;
        doc.layers.add(off).expect("INS_OFF");
        let mut frozen = Layer::new("INS_FROZEN");
        frozen.flags.frozen = true;
        doc.layers.add(frozen).expect("INS_FROZEN");
        doc.layers.add(Layer::new("VIS")).expect("VIS");

        let mut br = BlockRecord::new("BLK");
        let mut l0 = Line::from_coords(0.0, 0.0, 0.0, 1000.0, 500.0, 0.0);
        l0.common.layer = "0".into();
        br.entity_handles.push(doc.add_entity(EntityType::Line(l0)).expect("l0"));
        let mut lv = Line::from_coords(10.0, 20.0, 0.0, 40.0, 60.0, 0.0);
        lv.common.layer = "VIS".into();
        br.entity_handles.push(doc.add_entity(EntityType::Line(lv)).expect("lv"));
        doc.block_records.add(br).expect("BLK");

        let mut ins_off = Insert::new("BLK", Vector3::ZERO);
        ins_off.common.layer = "INS_OFF".into();
        let ins_off_ent = EntityType::Insert(Box::new(ins_off));

        let mut ins_frz = Insert::new("BLK", Vector3::new(2000.0, 0.0, 0.0));
        ins_frz.common.layer = "INS_FROZEN".into();
        let ins_frz_ent = EntityType::Insert(Box::new(ins_frz));

        let ls = cad_kernel::build_layer_states(&doc);
        let ents: Vec<&EntityType> = vec![&ins_off_ent, &ins_frz_ent];
        let blk_bboxes = crate::geometry_core::compute_block_bboxes(&doc, &ls);
        let ctx = DrawingScaleContext::from_doc_and_ents(&doc, &ents, &ls, &blk_bboxes);
        assert!((ctx.sheet_w - 30.0).abs() < 1e-6, "got sheet_w={}", ctx.sheet_w);
        assert!((ctx.sheet_h - 40.0).abs() < 1e-6, "got sheet_h={}", ctx.sheet_h);

        // Empty block on OFF/FROZEN/ON layers contributes no geometry.
        doc.block_records.add(BlockRecord::new("EMPTY")).expect("EMPTY");
        let empty_on = EntityType::Insert(Box::new(Insert::new("EMPTY", Vector3::new(9000.0, 9000.0, 0.0))));
        let mut empty_off_ins = Insert::new("EMPTY", Vector3::new(8000.0, 8000.0, 0.0));
        empty_off_ins.common.layer = "INS_OFF".into();
        let empty_off = EntityType::Insert(Box::new(empty_off_ins));
        let blk_bboxes = crate::geometry_core::compute_block_bboxes(&doc, &ls);
        let ctx_empty = DrawingScaleContext::from_doc_and_ents(&doc, &[&empty_on, &empty_off], &ls, &blk_bboxes);
        assert!((ctx_empty.sheet_w - 100.0).abs() < 1e-6 && (ctx_empty.sheet_h - 100.0).abs() < 1e-6);

        // Explicitly invisible INSERT hides even its explicit ON child.
        let mut inv_ins = Insert::new("BLK", Vector3::new(5000.0, 0.0, 0.0));
        inv_ins.common.invisible = true;
        let inv_ent = EntityType::Insert(Box::new(inv_ins));
        let ctx_inv = DrawingScaleContext::from_doc_and_ents(&doc, &[&inv_ent], &ls, &blk_bboxes);
        assert!((ctx_inv.sheet_w - 100.0).abs() < 1e-6 && (ctx_inv.sheet_h - 100.0).abs() < 1e-6);

        // Nested INSERT on layer "0" inside an OFF INSERT still shows its explicit VIS child.
        let mut outer_br = BlockRecord::new("OUTER");
        let mut inner_ins = Insert::new("BLK", Vector3::ZERO);
        inner_ins.common.layer = "0".into();
        outer_br.entity_handles.push(doc.add_entity(EntityType::Insert(Box::new(inner_ins))).expect("inner"));
        doc.block_records.add(outer_br).expect("OUTER");
        let mut outer_ins = Insert::new("OUTER", Vector3::ZERO);
        outer_ins.common.layer = "INS_OFF".into();
        let outer_ent = EntityType::Insert(Box::new(outer_ins));
        let blk_bboxes = crate::geometry_core::compute_block_bboxes(&doc, &ls);
        let ctx_nested = DrawingScaleContext::from_doc_and_ents(&doc, &[&outer_ent], &ls, &blk_bboxes);
        assert!((ctx_nested.sheet_w - 30.0).abs() < 1e-6, "nested sheet_w={}", ctx_nested.sheet_w);
        assert!((ctx_nested.sheet_h - 40.0).abs() < 1e-6, "nested sheet_h={}", ctx_nested.sheet_h);
    }
}


