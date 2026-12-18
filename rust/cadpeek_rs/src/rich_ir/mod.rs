//! v9.0 Style-Aware Rich Scene Intermediate Representation (`RichSceneIR`)
//! and 6 Core Fidelity Engines powered by `acadrust 0.6.9`:
//!
//! 1. `SortOrderIndex` (`SORTENTSTABLE` / `DRAWORDER`) — exact AutoCAD draw-order preservation.
//! 2. `linetype` (`LineTypeComplexData`) — municipal/civil complex text & shape linetypes.
//! 3. `builtin_shx` — license-clean embedded single-stroke engineering & `ltypeshp` glyphs.
//! 4. `raster_vpclip` — safe `image 0.25` `RasterImage` decoding/clipping & non-rectangular `VPCLIP`.
//! 5. `explode_bridge` — `EntityType::explode()` for block-less `Dimension` & 3D ACIS wireframes.
//! 6. `normalize` — single lossless frontend normalizing `CadDocument` (+ XREF + XCLIP + VPCLIP
//!    + SORTENTSTABLE + MINSERT + HATCH + TABLE + DIMENSION) into a unified `RichSceneIR`
//!    consumed by all downstream rendering/export backends (`svg_labels`, `pdf_export`, `render`, `tiles`).

pub mod builtin_shx;
pub mod explode_bridge;
pub mod linetype;
pub mod normalize;
pub mod raster_vpclip;
pub(crate) mod text_layout;

use acadrust::objects::{ObjectType, SortEntitiesTable};
use acadrust::{CadDocument, EntityType, Handle};
use std::collections::HashMap;
use std::sync::Arc;

pub use normalize::{build_rich_scene_ir, build_rich_scene_ir_prepared, PreparedLayout};
pub(crate) use normalize::build_rich_scene_ir_prepared_with_font;

// ============================================================================
// 1. SORTENTSTABLE (DRAWORDER) Index
// ============================================================================

/// O(N) lookup table mapping `BlockRecord` handles (e.g. `*Model_Space`, `*Paper_Space`,
/// or named blocks) to their `SORTENTSTABLE` draw-order table.
#[derive(Default)]
pub struct SortOrderIndex<'a> {
    by_block_handle: HashMap<u64, &'a SortEntitiesTable>,
}

impl<'a> SortOrderIndex<'a> {
    /// Build a `SortOrderIndex` in a single O(N) pass over `doc.objects`.
    /// Checks both `st.block_owner_handle` (DXF 330) and extension dictionary `"ACAD_SORTENTS"`.
    pub fn build(doc: &'a CadDocument) -> Self {
        let mut by_block_handle: HashMap<u64, &'a SortEntitiesTable> = HashMap::new();
        let mut tables_by_handle: HashMap<u64, &'a SortEntitiesTable> = HashMap::new();

        // Collect and sort deterministically by handle so duplicate SORTENTSTABLE objects
        // always resolve identically across runs (zero HashMap iteration-order jitter).
        let mut sort_tables: Vec<&'a SortEntitiesTable> = doc
            .objects
            .values()
            .filter_map(|obj| match obj {
                ObjectType::SortEntitiesTable(st) => Some(st),
                _ => None,
            })
            .collect();
        sort_tables.sort_by_key(|st| (st.block_owner_handle.value(), st.handle.value()));

        for st in sort_tables {
            if !st.handle.is_null() {
                tables_by_handle.insert(st.handle.value(), st);
            }
            if !st.block_owner_handle.is_null() {
                // Later handles override earlier ones per AutoCAD DRAWORDER protocol.
                by_block_handle.insert(st.block_owner_handle.value(), st);
            }
        }

        // Secondary resolution via Dictionary("ACAD_SORTENTS") -> SortEntitiesTable
        if !tables_by_handle.is_empty() {
            let mut sort_dics: Vec<(u64, u64, u64)> = doc
                .objects
                .values()
                .filter_map(|obj| match obj {
                    ObjectType::Dictionary(dic) if !dic.owner.is_null() => dic
                        .entries
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("ACAD_SORTENTS"))
                        .map(|(_, h)| (dic.owner.value(), dic.handle.value(), h.value())),
                    _ => None,
                })
                .collect();
            sort_dics.sort_unstable();
            for (owner_h, _dic_h, st_h) in sort_dics {
                if let Some(&st) = tables_by_handle.get(&st_h) {
                    by_block_handle.entry(owner_h).or_insert(st);
                }
            }
        }

        Self { by_block_handle }
    }

    #[inline]
    pub fn get(&self, block_record_handle: Handle) -> Option<&'a SortEntitiesTable> {
        self.by_block_handle.get(&block_record_handle.value()).copied()
    }

    // Preserve creation order for ties. Borrow unsorted input, and reuse an
    // owned layout's allocation when the caller no longer needs creation order.
    fn ordered<'b, T: Clone>(
        &self,
        block: Handle,
        mut rows: std::borrow::Cow<'b, [T]>,
        handle: impl Fn(&T) -> Handle,
    ) -> std::borrow::Cow<'b, [T]> {
        if let Some(table) = self.get(block).filter(|t| !t.is_empty() && rows.len() > 1) {
            rows.to_mut().sort_by_cached_key(|row| table.effective_sort_handle(handle(row)).value());
        }
        rows
    }

    pub(crate) fn handle_view<'b>(
        &self,
        block: Handle,
        handles: &'b [Handle],
    ) -> std::borrow::Cow<'b, [Handle]> {
        self.ordered(block, handles.into(), |h| *h)
    }

    pub(crate) fn entity_view<'b, 'doc>(
        &self,
        block: Handle,
        entities: std::borrow::Cow<'b, [&'doc EntityType]>,
    ) -> std::borrow::Cow<'b, [&'doc EntityType]> {
        self.ordered(block, entities, |e| e.common().handle)
    }

    /// Owned draw-order handles for callers that retain or modify the list.
    pub fn ordered_handles(&self, block: Handle, handles: &[Handle]) -> Vec<Handle> {
        self.handle_view(block, handles).into_owned()
    }

    /// Owned entity references in draw order.
    pub fn ordered_entities<'b>(&self, block: Handle, ents: &[&'b EntityType]) -> Vec<&'b EntityType> {
        self.entity_view(block, ents.into()).into_owned()
    }
}

// ============================================================================
// 2. Compact Deduplicated StyleTable & RichPrimitive Stream
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StyleId(pub u32);

/// Color resolved through `ByBlock` and `ByLayer` inheritance so every downstream
/// backend (`light`/`dark`/`bw` + `.ctb`) can evaluate exact stroke/fill RGB & CTB lineweight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolvedColor {
    /// AutoCAD Color Index `1..=255` (subject to theme & `.ctb` LUT).
    Aci(u8),
    /// CAD 24-bit TrueColor (subject to theme contrast adjust for strokes, authentic RGB for fills).
    Rgb([u8; 3]),
    /// Literal fixed UI/placeholder RGB (bypasses theme contrast adjustment).
    FixedRgb([u8; 3]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RichFillRule {
    EvenOdd,
    Winding,
}

/// Compact deduplicated rendering style entry (typically dozens to hundreds per drawing).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StyleEntry {
    pub layer_name: String,
    pub color: ResolvedColor,
    pub alpha: u8,
    /// Explicit physical lineweight in hundredths of a millimeter (`Some(25)` = 0.25 mm),
    /// or `None` for default lineweight (preserving exact CTB vs entity lineweight precedence).
    pub lineweight_mm_x100: Option<u16>,
    /// Resolved lowercase linetype name (`"continuous"`, `"dashed"`, etc.).
    pub linetype_name: String,
    /// Quantized world linetype scale (`ent_scale * $LTSCALE * vp_lt_scale * 1000`,
    /// where `vp_lt_scale` applies only when `$PSLTSCALE == 0`; excludes INSERT matrix
    /// scale to match AutoCAD). Backends multiply by `vp.scale` to get pixel/point dash lengths.
    pub linetype_scale_x1000: u32,
}

impl StyleEntry {
    #[inline]
    pub fn world_lt_scale(&self) -> f64 {
        ((self.linetype_scale_x1000 as f64) / 1000.0).max(1e-4)
    }

    #[inline]
    pub fn effective_aci(&self) -> u16 {
        match self.color {
            ResolvedColor::Aci(i) => i as u16,
            ResolvedColor::Rgb(_) | ResolvedColor::FixedRgb(_) => 7,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct StyleTable {
    entries: Vec<StyleEntry>,
    /// Hash buckets mapping `StyleEntry` hash -> indices into `entries`, avoiding both
    /// duplicate `StyleEntry` storage and temporary `String` allocations on cache hit.
    buckets: HashMap<u64, Vec<StyleId>>,
}

impl StyleTable {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    fn hash_parts(
        layer_name: &str,
        color: ResolvedColor,
        alpha: u8,
        lineweight_mm_x100: Option<u16>,
        linetype_name: &str,
        linetype_scale_x1000: u32,
    ) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        layer_name.hash(&mut h);
        color.hash(&mut h);
        alpha.hash(&mut h);
        lineweight_mm_x100.hash(&mut h);
        linetype_name.hash(&mut h);
        linetype_scale_x1000.hash(&mut h);
        h.finish()
    }

    /// Zero-allocation style lookup/interning on cache hit (99%+ of CAD entities).
    pub fn intern_ref(
        &mut self,
        layer_name: &str,
        color: ResolvedColor,
        alpha: u8,
        lineweight_mm_x100: Option<u16>,
        linetype_name: &str,
        linetype_scale_x1000: u32,
    ) -> StyleId {
        let h = Self::hash_parts(
            layer_name,
            color,
            alpha,
            lineweight_mm_x100,
            linetype_name,
            linetype_scale_x1000,
        );
        if let Some(bucket) = self.buckets.get(&h) {
            for &id in bucket {
                if let Some(existing) = self.entries.get(id.0 as usize) {
                    if existing.color == color
                        && existing.alpha == alpha
                        && existing.lineweight_mm_x100 == lineweight_mm_x100
                        && existing.linetype_scale_x1000 == linetype_scale_x1000
                        && existing.layer_name == layer_name
                        && existing.linetype_name == linetype_name
                    {
                        return id;
                    }
                }
            }
        }
        let id = StyleId(self.entries.len() as u32);
        self.entries.push(StyleEntry {
            layer_name: layer_name.to_string(),
            color,
            alpha,
            lineweight_mm_x100,
            linetype_name: linetype_name.to_string(),
            linetype_scale_x1000,
        });
        self.buckets.entry(h).or_default().push(id);
        id
    }

    pub fn intern(&mut self, entry: StyleEntry) -> StyleId {
        let h = Self::hash_parts(
            &entry.layer_name,
            entry.color,
            entry.alpha,
            entry.lineweight_mm_x100,
            &entry.linetype_name,
            entry.linetype_scale_x1000,
        );
        if let Some(bucket) = self.buckets.get(&h) {
            for &id in bucket {
                if self.entries.get(id.0 as usize) == Some(&entry) {
                    return id;
                }
            }
        }
        let id = StyleId(self.entries.len() as u32);
        self.entries.push(entry);
        self.buckets.entry(h).or_default().push(id);
        id
    }

    #[inline]
    pub fn get(&self, id: StyleId) -> Option<&StyleEntry> {
        self.entries.get(id.0 as usize)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &StyleEntry> {
        self.entries.iter()
    }
}

/// World-space clipping region (XCLIP / VPCLIP / nested clip stack).
#[derive(Debug, Clone)]
pub struct ClipRegion {
    pub polygon_world: Vec<[f64; 2]>,
    pub inverted: bool,
    /// Optional enclosing clip region index (e.g. XCLIP nested inside a PaperSpace VPCLIP).
    pub parent_clip: Option<u32>,
}

/// Return the declared XCLIP ancestors and optional paper viewport, outermost first.
/// Normalization appends children after parents. Ignore forward links and cycles.
pub(crate) fn clip_chain(
    clips: &[ClipRegion],
    mut current: Option<u32>,
) -> impl Iterator<Item = u32> {
    let mut ids = [0u32; crate::MAX_BLOCK_DEPTH + 1];
    let mut len = 0;
    while let Some(id) = current {
        let Some(region) = clips.get(id as usize) else { break };
        let Some(slot) = ids.get_mut(len) else { break };
        *slot = id;
        len += 1;
        current = region.parent_clip.filter(|&parent| parent < id);
    }
    ids.into_iter().take(len).rev()
}

impl ClipRegion {
    pub fn world_bbox(&self) -> Option<[f64; 4]> {
        if self.polygon_world.is_empty() {
            return None;
        }
        let (mut x0, mut y0, mut x1, mut y1) =
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for p in &self.polygon_world {
            if p[0].is_finite() && p[1].is_finite() {
                x0 = x0.min(p[0]);
                y0 = y0.min(p[1]);
                x1 = x1.max(p[0]);
                y1 = y1.max(p[1]);
            }
        }
        if x0 <= x1 && y0 <= y1 {
            Some([x0, y0, x1, y1])
        } else {
            None
        }
    }
}

/// Analytical tiling line family for vector HATCH patterns (consumed by `krilla::paint::Pattern`
/// in `pdf_export.rs` so solid/parallel/crosshatch fills emit compact PDF `/PatternType 1` tiles
/// instead of expanding into thousands of individual line segments).
#[derive(Debug, Clone, Copy)]
pub struct HatchTilingLine {
    pub angle_rad: f64,
    pub spacing_world: f64,
    pub origin_world: [f64; 2],
}

/// Analytical 2-stop linear gradient metadata for CAD Gradient HATCH entities (consumed by
/// `krilla::paint::LinearGradient` in `pdf_export.rs` to emit native PDF `/ShadingType 2`).
#[derive(Debug, Clone, Copy)]
pub struct GradientFillMeta {
    pub color0: ResolvedColor,
    pub color1: ResolvedColor,
    pub angle_rad: f64,
}

/// Boxed payload for [`RichPrimitive::StrokeSegments`] to keep the enum inline size compact.
#[derive(Debug, Clone)]
pub struct StrokeSegmentsData {
    pub segments: Vec<([f64; 2], [f64; 2])>,
    pub style: StyleId,
    pub width_mul: f32,
    pub force_solid: bool,
    /// Optional HATCH boundary loops used to clip pattern strokes.
    pub hatch_clip_loops: Option<(Vec<Vec<[f64; 2]>>, RichFillRule)>,
    /// Optional analytical parallel line families for native PDF Tiling Pattern fills.
    pub hatch_tiling: Option<Vec<HatchTilingLine>>,
    pub clip_id: Option<u32>,
}

/// Boxed payload for [`RichPrimitive::RasterQuad`] to keep the enum inline size compact.
#[derive(Debug, Clone)]
pub struct RasterQuadData {
    pub spec: raster_vpclip::RasterQuadSpec,
    pub decoded: Arc<raster_vpclip::DecodedRasterImage>,
    pub style: StyleId,
    pub clip_id: Option<u32>,
}

/// Boxed payload for [`RichPrimitive::PositionedText`] to keep the enum inline size compact
/// (prevents ~240 B text metadata from bloating every `StrokePolyline` / `Circle` in the scene).
#[derive(Debug, Clone)]
pub struct PositionedTextData {
    pub text: String,
    pub anchor_world: [f64; 2],
    pub height_world: f64,
    pub width_factor: f64,
    /// World-space rotation angle in radians (via `effective_text_rot`).
    pub rotation_rad: f64,
    pub align_x: f32,
    pub align_y: f32,
    pub underlined: bool,
    /// Resolved SHX/font file pair `(primary_font, big_font)` from active doc/XREF `TextStyle`.
    pub primary_font: String,
    pub big_font: String,
    /// CAD entity kind (`"TEXT"`, `"MTEXT"`, `"ATTRIB"`, `"DIMENSION"`, `"TABLE"`, `"MULTILEADER"`, `"TOLERANCE"`, `"LINETYPE"`, `"PLACEHOLDER"`).
    pub etype: &'static str,
    pub handle: Option<String>,
    /// True for real CAD annotations exported into `labels-json`; false for linetype/placeholder text.
    pub is_label: bool,
    /// Links wrapped lines of one `MText` or `Table` cell for unified `labels-json` bbox merging.
    pub label_group: Option<u32>,
    /// Full unsplit text on the first line of a multi-line `label_group` (for `labels-json`).
    pub group_full_text: Option<String>,
    /// Original entity anchor for `label_group` (for `labels-json` `world_xy`).
    pub group_anchor_world: Option<[f64; 2]>,
    pub style: StyleId,
    pub clip_id: Option<u32>,
}

/// Unified, draw-order-sorted rendering primitive consumed by all downstream backends.
/// Coordinates are stored in unrotated CAD WCS; backends apply `ir.ucs_deg` in their viewport projection.
#[derive(Debug, Clone)]
pub enum RichPrimitive {
    StrokePolyline {
        pts: Vec<[f64; 2]>,
        closed: bool,
        style: StyleId,
        /// Stroke width multiplier on top of style lineweight (e.g. `1.0`, `0.85`, `0.75`).
        width_mul: f32,
        /// Optional world-space constant polyline width (`LWPOLYLINE.constant_width * mat.scale_est()`).
        constant_width_world: f64,
        /// Force solid stroke ignoring style linetype dash (e.g. table borders, complex linetype dashes, SHX).
        force_solid: bool,
        /// Optional fixed screen-space dash `[on_px, off_px]` (e.g. placeholder dashed box).
        explicit_dash_px: Option<[f32; 2]>,
        clip_id: Option<u32>,
    },
    /// Batched line segments (3D mesh wireframes & clipped vector HATCH pattern lines).
    StrokeSegments(Box<StrokeSegmentsData>),
    FilledContours {
        contours: Vec<Vec<[f64; 2]>>,
        fill_rule: RichFillRule,
        /// `true`: use `PaletteLut::resolve_fill` (SOLID / solid HATCH); `false`: use stroke palette.
        use_fill_palette: bool,
        /// Optional explicit alpha (e.g. `Some(36)` for sub-pixel hatch wash). `None` uses `style.alpha`.
        alpha_override: Option<u8>,
        /// Optional 2-stop gradient metadata for CAD Gradient HATCH (`krilla::paint::LinearGradient`).
        gradient: Option<Box<GradientFillMeta>>,
        style: StyleId,
        clip_id: Option<u32>,
    },
    WipeoutMask {
        polygon: Vec<[f64; 2]>,
        style: StyleId,
        clip_id: Option<u32>,
    },
    RasterQuad(Box<RasterQuadData>),
    /// Uniformly scaled CAD `CIRCLE` (non-complex linetype) so SVG/PDF can emit native vector circles
    /// and tiles can tessellate crisply at every zoom level.
    Circle {
        center: [f64; 2],
        radius: f64,
        style: StyleId,
        width_mul: f32,
        force_solid: bool,
        clip_id: Option<u32>,
    },
    /// CAD `POINT` entity drawn as a small cross at fixed screen-space radius (~1.6 px).
    PointMarker {
        pos: [f64; 2],
        style: StyleId,
        clip_id: Option<u32>,
    },
    PositionedText(Box<PositionedTextData>),
}

impl RichPrimitive {
    #[inline]
    pub fn style_id(&self) -> StyleId {
        match self {
            Self::StrokePolyline { style, .. }
            | Self::FilledContours { style, .. }
            | Self::WipeoutMask { style, .. }
            | Self::Circle { style, .. }
            | Self::PointMarker { style, .. } => *style,
            Self::StrokeSegments(d) => d.style,
            Self::RasterQuad(d) => d.style,
            Self::PositionedText(d) => d.style,
        }
    }

    #[inline]
    pub fn clip_id(&self) -> Option<u32> {
        match self {
            Self::StrokePolyline { clip_id, .. }
            | Self::FilledContours { clip_id, .. }
            | Self::WipeoutMask { clip_id, .. }
            | Self::Circle { clip_id, .. }
            | Self::PointMarker { clip_id, .. } => *clip_id,
            Self::StrokeSegments(d) => d.clip_id,
            Self::RasterQuad(d) => d.clip_id,
            Self::PositionedText(d) => d.clip_id,
        }
    }

    /// Compute the unrotated CAD WCS axis-aligned bounding box `[xmin, ymin, xmax, ymax]`.
    pub fn world_bbox(&self) -> Option<[f64; 4]> {
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        let mut push = |x: f64, y: f64| {
            if x.is_finite() && y.is_finite() {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        };
        match self {
            Self::StrokePolyline { pts, .. } => {
                for p in pts {
                    push(p[0], p[1]);
                }
            }
            Self::StrokeSegments(d) => {
                if let Some((loops, _)) = &d.hatch_clip_loops {
                    for ring in loops {
                        for p in ring {
                            push(p[0], p[1]);
                        }
                    }
                } else {
                    for (a, b) in &d.segments {
                        push(a[0], a[1]);
                        push(b[0], b[1]);
                    }
                }
            }
            Self::FilledContours { contours, .. } => {
                for ring in contours {
                    for p in ring {
                        push(p[0], p[1]);
                    }
                }
            }
            Self::WipeoutMask { polygon, .. } => {
                for p in polygon {
                    push(p[0], p[1]);
                }
            }
            Self::RasterQuad(d) => {
                let spec = &d.spec;
                let w = spec.pixel_size[0].max(1) as f64;
                let h = spec.pixel_size[1].max(1) as f64;
                let ox = spec.origin[0];
                let oy = spec.origin[1];
                let ux = spec.u_vec[0] * w;
                let uy = spec.u_vec[1] * w;
                let vx = spec.v_vec[0] * h;
                let vy = spec.v_vec[1] * h;
                push(ox, oy);
                push(ox + ux, oy + uy);
                push(ox + ux + vx, oy + uy + vy);
                push(ox + vx, oy + vy);
            }
            Self::Circle { center, radius, .. } => {
                let r = radius.abs();
                push(center[0] - r, center[1] - r);
                push(center[0] + r, center[1] + r);
            }
            Self::PointMarker { pos, .. } => {
                push(pos[0], pos[1]);
            }
            Self::PositionedText(d) => {
                let h = d.height_world.abs().max(1e-4);
                let w = crate::estimate_cad_text_width(&d.text, h, d.width_factor);
                let pad = w.max(h * 2.0);
                push(d.anchor_world[0] - pad, d.anchor_world[1] - pad);
                push(d.anchor_world[0] + pad, d.anchor_world[1] + pad);
            }
        }
        if x0 <= x1 && y0 <= y1 {
            Some([x0, y0, x1, y1])
        } else {
            None
        }
    }
}

/// Options controlling how [`build_rich_scene_ir_prepared`] tessellates and culls a `CadDocument`.
#[derive(Debug, Clone)]
pub struct RichBuildOptions {
    pub px_per_unit: f64,
    /// Optional UCS-rotated viewport bbox `[xmin, ymin, xmax, ymax]` for early top-level entity culling.
    pub cull_bbox: Option<[f64; 4]>,
    /// World span for infinite `Ray` / `XLine` rays (typically `max(w_px, h_px) / px_per_unit * 2.0`).
    pub view_span_world: f64,
    /// Enable sub-pixel culling when visible entities exceed 60,000.
    pub allow_subpixel_cull: bool,
    /// Enable mega-drawing simplification guard (>250,000 entities, e.g. SVG).
    pub allow_mega_guard: bool,
    /// Fast path for `labels-json`: skip non-text primitives completely.
    pub text_only: bool,
    /// Expand complex linetypes (`---GAS---` / shapes) into inline strokes & texts.
    pub expand_complex_linetypes: bool,
    /// Generate vector HATCH pattern segments clipped to boundaries.
    pub generate_hatch_patterns: bool,
    /// Decode attached `RasterImage` bitmaps into `RasterQuad` (otherwise placeholder).
    pub decode_rasters: bool,
    /// Optional explicit SHX directory for complex linetype shape glyphs.
    pub shx_dir: Option<String>,
    /// Optional case-insensitive layer allowlist restricting emitted non-Insert primitives.
    pub layer_filter: Option<std::collections::HashSet<String>>,
}

impl Default for RichBuildOptions {
    fn default() -> Self {
        Self {
            px_per_unit: 1.0,
            cull_bbox: None,
            view_span_world: 1000.0,
            allow_subpixel_cull: false,
            allow_mega_guard: false,
            text_only: false,
            expand_complex_linetypes: true,
            generate_hatch_patterns: true,
            decode_rasters: true,
            shx_dir: None,
            layer_filter: None,
        }
    }
}

// Append-only ranges. A complex linetype can emit many strokes and labels.
#[derive(Debug, Clone, Default)]
struct Origins {
    paths: Vec<(usize, String, String)>,
    ranges: Vec<(std::ops::Range<usize>, u64, usize)>,
}

impl Origins {
    fn path(&self, mut id: usize) -> (Arc<[String]>, Arc<[String]>) {
        let (mut blocks, mut inserts) = (Vec::new(), Vec::new());
        while id != 0 {
            let (parent, name, key) = &self.paths[id - 1];
            blocks.push(name.clone());
            inserts.push(key.clone());
            id = *parent;
        }
        blocks.reverse();
        inserts.reverse();
        (blocks.into(), inserts.into())
    }
}

/// Unified style-aware Rich Scene IR produced by the single frontend normalizer.
#[derive(Debug, Clone)]
pub struct RichSceneIR {
    pub raw_layout: String,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub styles: StyleTable,
    pub clips: Vec<ClipRegion>,
    /// Merged dash-element tables from parent document and all resolved XREFs (keyed lowercase).
    pub linetypes: HashMap<String, Vec<f64>>,
    /// `$PSLTSCALE` (AutoCAD paper-space linetype scaling flag).
    pub paper_space_linetype_scaling: bool,
    /// `$MEASUREMENT == 1` (true = Metric ISO mm `.lin`, false = Imperial ANSI inch `.lin`).
    pub measurement_metric: bool,
    pub primitives: Vec<RichPrimitive>,
    origins: Origins,
    pub visible_entities: usize,
    pub visible_texts: usize,
    pub has_image: bool,
    pub has_underlay: bool,
    pub viewport_rendered: bool,
    pub unsupported_count: usize,
    pub unsupported_kinds: Vec<&'static str>,
    pub used_draworder: bool,
    pub complex_linetype_texts: usize,
    pub exploded_fallbacks: usize,
    pub raster_quads: usize,
    pub nonrect_vpclips: usize,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
}

impl RichSceneIR {
    /// Never publish a partial drawing after a single MTEXT exceeded the layout budget.
    pub(crate) fn check_text_layout(&self) -> Result<(), String> {
        if self.unsupported_kinds.contains(&"MTEXT_RUN_LIMIT") {
            return Err("ResourceLimit: MTEXT exceeds the styled text run limit".to_owned());
        }
        crate::cache_version::check_cancelled()
    }

    /// Project this [`RichSceneIR`] into the shared [`cad_kernel::CanonicalScene`] contract
    /// (deduplicated visual styles, exact polygonal/inverted clip regions, and R*-Tree).
    pub fn to_canonical_scene(&self) -> cad_kernel::CanonicalScene {
        let styles: Vec<cad_kernel::CanonicalVisualStyle> = self
            .styles
            .iter()
            .map(|se| {
                let (aci, rgb) = match se.color {
                    ResolvedColor::Aci(i) => (Some(i), [255, 255, 255]),
                    ResolvedColor::Rgb(c) | ResolvedColor::FixedRgb(c) => (None, c),
                };
                cad_kernel::CanonicalVisualStyle {
                    layer_name: se.layer_name.clone(),
                    aci,
                    rgb,
                    lineweight_mm: se.lineweight_mm_x100.map(|v| (v as f64) / 100.0),
                    linetype_name: se.linetype_name.clone(),
                    world_lt_scale: se.world_lt_scale(),
                }
            })
            .collect();
        let mut invalid_parents = 0;
        let clips: Vec<cad_kernel::CanonicalClipRegion> = self
            .clips
            .iter()
            .enumerate()
            .map(|(index, cl)| cad_kernel::CanonicalClipRegion {
                polygon: cl.polygon_world.clone(),
                inverted: cl.inverted,
                parent_clip: cl.parent_clip.filter(|&parent| {
                    let valid = (parent as usize) < index;
                    invalid_parents += usize::from(!valid);
                    valid
                }),
            })
            .collect();
        let mut invalid_clips = 0usize;
        let mut entities: Vec<cad_kernel::CanonicalEntity> =
            Vec::with_capacity(self.primitives.len());
        let mut ranges = self.origins.ranges.iter().peekable();
        let mut paths = rustc_hash::FxHashMap::default();
        for (index, prim) in self.primitives.iter().enumerate() {
            let Some(bbox) = prim.world_bbox() else {
                continue;
            };
            let style_id = prim.style_id().0;
            let layer = self
                .styles
                .get(prim.style_id())
                .map(|s| s.layer_name.clone())
                .unwrap_or_default();
            let clip_id = match prim.clip_id() {
                None => 0,
                Some(c) if (c as usize) < clips.len() && c < u16::MAX as u32 => c as u16 + 1,
                Some(_) => {
                    invalid_clips += 1;
                    0
                }
            };
            let (etype, text, handle_hex, flags) = match prim {
                RichPrimitive::StrokePolyline { closed, .. } => (
                    "POLYLINE",
                    None,
                    String::new(),
                    if *closed {
                        cad_kernel::canonical_scene::FLAG_CLOSED
                    } else {
                        0
                    },
                ),
                RichPrimitive::StrokeSegments(_) => ("SEGMENTS", None, String::new(), 0),
                RichPrimitive::FilledContours { .. } => (
                    "HATCH",
                    None,
                    String::new(),
                    cad_kernel::canonical_scene::FLAG_CLOSED,
                ),
                RichPrimitive::WipeoutMask { .. } => (
                    "WIPEOUT",
                    None,
                    String::new(),
                    cad_kernel::canonical_scene::FLAG_CLOSED,
                ),
                RichPrimitive::RasterQuad(_) => ("IMAGE", None, String::new(), 0),
                RichPrimitive::Circle { .. } => (
                    "CIRCLE",
                    None,
                    String::new(),
                    cad_kernel::canonical_scene::FLAG_CLOSED,
                ),
                RichPrimitive::PointMarker { .. } => ("POINT", None, String::new(), 0),
                RichPrimitive::PositionedText(d) => (
                    d.etype,
                    Some(d.text.clone()),
                    d.handle.clone().unwrap_or_default(),
                    cad_kernel::canonical_scene::FLAG_IS_TEXT,
                ),
            };
            while ranges.peek().is_some_and(|r| r.0.end <= index) {
                ranges.next();
            }
            let source = ranges.peek().filter(|r| r.0.contains(&index));
            let handle = source.map(|r| r.1)
                .or_else(|| u64::from_str_radix(&handle_hex, 16).ok()).unwrap_or(0);
            let path_id = source.map_or(0, |r| r.2);
            let (block_path, insert_handle_path) =
                paths.entry(path_id).or_insert_with(|| self.origins.path(path_id)).clone();
            entities.push(cad_kernel::CanonicalEntity {
                handle,
                etype: etype.to_string(),
                layer,
                bbox,
                length: 0.0,
                area: 0.0,
                text,
                block_path,
                insert_handle_path,
                style_id,
                clip_id,
                flags,
            });
        }
        let mut degraded_reasons = Vec::new();
        if invalid_parents != 0 {
            degraded_reasons.push(format!("canonical_invalid_clip_parent({invalid_parents})"));
        }
        if invalid_clips != 0 {
            degraded_reasons.push(format!("canonical_unresolved_clip({invalid_clips})"));
        }
        cad_kernel::CanonicalScene::from_entities(
            String::new(),
            self.active_layout.clone(),
            self.ucs_deg,
            styles,
            clips,
            entities,
            cad_kernel::CanonicalDiagnostics {
                depth_truncated_count: self.depth_truncated_count,
                cycle_refs_count: self.cycle_refs_count,
                invalid_entities_skipped: 0,
                occluded_entities_count: 0,
                bbox_outliers_excluded: 0,
                degraded_reasons,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Hatch, Line, Text};
    use acadrust::objects::{Dictionary, SortEntitiesTable};
    use acadrust::tables::{LineType, LineTypeComplexContent, LineTypeComplexData, LineTypeElement};
    use acadrust::types::Vector3;
    use std::path::Path;

    #[test]
    fn canonical_keeps_clip_chain_without_aliasing_invalid_indices() {
        let doc = acadrust::CadDocument::new();
        let mut rich = build_rich_scene_ir(&doc, Path::new(""), "Model", false, None).unwrap();
        let clip = |parent_clip: Option<u32>| ClipRegion {
            polygon_world: vec![[0., 0.], [3., 0.], [3., 2.], [0., 2.]],
            inverted: parent_clip.is_some(),
            parent_clip,
        };
        rich.clips = vec![clip(None), clip(Some(0)), clip(Some(2))];
        assert!(clip_chain(&rich.clips, Some(1)).eq([0, 1]));
        assert!(clip_chain(&rich.clips, Some(2)).eq([2]));
        assert!(clip_chain(&rich.clips, Some(u32::MAX)).next().is_none());
        rich.primitives = [1, 3, u16::MAX as u32, u32::MAX].map(|id| RichPrimitive::PointMarker {
            pos: [1., 1.], style: StyleId(0), clip_id: Some(id),
        }).into();
        let view = rich.to_canonical_scene();
        assert_eq!(view.clip_regions[1].parent_clip, Some(0));
        assert!(view.clip_regions[1].inverted);
        assert_eq!(view.clip_regions[2].parent_clip, None);
        assert_eq!(view.entities.iter().map(|e| e.clip_id).collect::<Vec<_>>(), [2, 0, 0, 0]);
        assert_eq!(view.diagnostics.degraded_reasons, [
            "canonical_invalid_clip_parent(1)", "canonical_unresolved_clip(3)"
        ]);
    }

    #[test]
    fn draw_order_borrows_unsorted_rows_and_reuses_owned_layouts() {
        use std::borrow::Cow;
        let block = Handle::new(21);
        let handles = [8, 3, 6, 2].map(Handle::new);
        let empty = SortOrderIndex::default();
        let view = empty.handle_view(block, &handles);
        assert!(matches!(view, Cow::Borrowed(_)));
        assert_eq!(view.as_ptr(), handles.as_ptr());

        let mut table = SortEntitiesTable::for_block(block);
        table.add_entry(handles[0], Handle::new(3));
        table.add_entry(handles[2], Handle::new(1));
        let index = SortOrderIndex { by_block_handle: HashMap::from([(block.value(), &table)]) };
        let expected = [6, 2, 8, 3].map(Handle::new);
        assert_eq!(index.handle_view(block, &handles).as_ref(), &expected);
        assert_eq!(index.ordered_handles(block, &handles), expected);
        assert_eq!(handles, [8, 3, 6, 2].map(Handle::new));
        assert!(matches!(index.handle_view(block, &handles[..1]), Cow::Borrowed(_)));

        let lines = handles.map(|h| {
            let mut line = Line::from_coords(0., 0., 0., 1., 1., 0.);
            line.common.handle = h;
            EntityType::Line(line)
        });
        let refs: Vec<_> = lines.iter().collect();
        let ptr = refs.as_ptr();
        assert_eq!(empty.entity_view(block, refs.as_slice().into()).as_ptr(), ptr);
        let sorted = index.entity_view(block, refs.into()).into_owned();
        assert_eq!(sorted.as_ptr(), ptr);
        assert_eq!(sorted.iter().map(|e| e.common().handle).collect::<Vec<_>>(), expected);
    }

    #[test]
    fn test_sort_entities_table_orders_hatch_behind_text() {
        let mut doc = CadDocument::new();
        let ms_handle = doc.block_records.get("*Model_Space").unwrap().handle;

        let mut t = Text::new();
        t.value = "VISIBLE_ON_TOP".to_string();
        t.insertion_point = Vector3::new(50.0, 50.0, 0.0);
        t.height = 10.0;
        let h_text = doc.add_entity(EntityType::Text(t)).unwrap();

        let mut hatch = Hatch::new();
        hatch.is_solid = true;
        let mut path = acadrust::entities::BoundaryPath::new();
        let hp = acadrust::entities::hatch::PolylineEdge::new(
            vec![
                acadrust::types::Vector2::new(0.0, 0.0),
                acadrust::types::Vector2::new(100.0, 0.0),
                acadrust::types::Vector2::new(100.0, 100.0),
                acadrust::types::Vector2::new(0.0, 100.0),
            ],
            true,
        );
        path.edges.push(acadrust::entities::BoundaryEdge::Polyline(hp));
        hatch.paths.push(path);
        let h_hatch = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();

        let st_h = doc.allocate_handle();
        let mut st = SortEntitiesTable::for_block(ms_handle);
        st.handle = st_h;
        st.add_entry(h_hatch, Handle::new(1));
        st.add_entry(h_text, Handle::new(9999));
        doc.objects.insert(st_h, ObjectType::SortEntitiesTable(st));

        let dic_h = doc.allocate_handle();
        let mut dic = Dictionary::new();
        dic.handle = dic_h;
        dic.owner = ms_handle;
        dic.add_entry("ACAD_SORTENTS", st_h);
        doc.objects.insert(dic_h, ObjectType::Dictionary(dic));

        let ir = build_rich_scene_ir(&doc, Path::new(""), "Model", false, None).unwrap();
        assert!(ir.used_draworder);
        assert_eq!(ir.primitives.len(), 2);
        assert!(
            matches!(ir.primitives[0], RichPrimitive::FilledContours { .. }),
            "HATCH must draw first (underneath)"
        );
        assert!(
            matches!(ir.primitives[1], RichPrimitive::PositionedText(_)),
            "TEXT must draw second (on top of solid HATCH)"
        );
    }

    #[test]
    fn test_rich_primitive_compact_size() {
        let sz = std::mem::size_of::<RichPrimitive>();
        assert!(
            sz <= 80,
            "RichPrimitive grew to {sz} bytes (> 80 B); box heavy variants to avoid scene RAM bloat"
        );
    }

    #[test]
    fn test_rich_scene_ir_complex_linetype_gas_emits_texts() {
        let mut doc = CadDocument::new();
        let mut lt = LineType::new("GAS_LINE");
        lt.elements.push(LineTypeElement {
            length: 12.0,
            complex: None,
        });
        lt.elements.push(LineTypeElement {
            length: -4.0,
            complex: Some(LineTypeComplexData {
                content: LineTypeComplexContent::Text {
                    text: "GAS".to_string(),
                },
                style_handle: Handle::NULL,
                scale: 2.5,
                rotation: 0.0,
                absolute_rotation: false,
                upright: true,
                source_flags: 0,
                offset: [-1.5, -1.0],
            }),
        });
        lt.elements.push(LineTypeElement {
            length: -4.0,
            complex: None,
        });
        doc.line_types.add(lt).unwrap();

        let mut ln = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
        ln.common.linetype = "GAS_LINE".to_string();
        doc.add_entity(EntityType::Line(ln)).unwrap();

        let ir = build_rich_scene_ir(&doc, Path::new(""), "Model", false, None).unwrap();
        assert!(
            ir.complex_linetype_texts >= 4,
            "expected repeated GAS texts, got {}",
            ir.complex_linetype_texts
        );
        assert!(ir
            .primitives
            .iter()
            .any(|p| matches!(p, RichPrimitive::PositionedText(d) if d.text == "GAS")));
    }
}
