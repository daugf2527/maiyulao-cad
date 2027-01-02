//! Pure-Rust vector PDF ingestion into `acadrust::CadDocument` via `hayro-interpret` (Issue #209).
//!
//! Projects CAD-exported vector PDFs (paths, Bézier circles/arcs, strokes, solid wall fills,
//! OCG optional-content layers, rotated pages, and positioned Unicode text runs) into the
//! single canonical `CadDocument` -> `NormalizedScene` pipeline so every read-only verb
//! (`inspect`, `query`, `measure`, `measure --rooms`, `measure --symbols`, `render`, `audit`,
//! `diff`) works uniformly across DWG, DXF, and vector PDF with zero parallel code paths.
//!
//! Safety & anti-hallucination guarantees:
//! - Strictly pure kernel (zero `domains::` imports, zero CJK/domain lexicons).
//! - Raster-only scanned PDFs (`0` vector paths + `0` text + `>=1` raster images) are flagged
//!   explicitly as `is_raster_only = true` with `$INSUNITS = 0` so downstream takeoff fails closed.
//! - Pages are classified by [`PdfPageContent`]; blank pages and pages whose only paint cannot be
//!   materialized are never written as zero-entity drawings reported as success (#919).
//! - Scale calibration reuses `scale_consensus::resolve_pdf_paper_scale` (`graphic_scale_bar`,
//!   `NTS` abstention, metric `1:N`, imperial `1/8" = 1'-0"` / `1" = 20'`). Uncalibrated or NTS
//!   PDFs keep `$INSUNITS = 0` (unitless paper mm) and never invent real-world metres/m².

use std::collections::{HashMap, HashSet};
use std::f64::consts::{PI, TAU};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, PolylineEdge};
use acadrust::entities::{
    Arc as CadArc, Circle as CadCircle, Ellipse as CadEllipse, Hatch as CadHatch,
    HatchStyleType, Line as CadLine, LwPolyline, Spline as CadSpline, Text as CadText,
    TextHorizontalAlignment, TextVerticalAlignment,
};
use acadrust::tables::{Layer, LineType};
use acadrust::{CadDocument, Color, EntityType, LineWeight, Vector2, Vector3};
use cad_kernel::origin::PaintOrigin;
use hayro_interpret::font::{Glyph, GlyphRun};
use hayro_interpret::hayro_cmap::BfString;
use hayro_interpret::hayro_syntax::object::dict::keys::NAME;
use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, String as PdfString};
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::kurbo::{self, Affine, BezPath, Cap, PathEl, Point, Rect, Shape};
use hayro_interpret::{
    interpret_page, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image,
    ImageDrawProps, InterpreterCache, InterpreterSettings, Paint, SoftMask,
};
use rayon::prelude::*;

use crate::error_classify::CadError;
use crate::pdf_clip::{ClipRegion, ClipRule, RectRelation, StrokeCut};
use crate::pdf_curves::{
    bez_to_biarc_polyline, bez_to_clamped_cubic_splines, classify_loop_external_flags,
    fit_circle_or_arc_exact, fit_ellipse_exact, FittedCurve, PdfCurveMode,
    BIARC_MAX_ERROR_PAPER_MM,
};
use crate::scale_consensus::{resolve_pdf_paper_scale_on_sheet, PdfScaleResolution, PdfScaleText};

pub(crate) const DIMENSION_TAG: &[u8] = b"MaiyulaoDimensionV1";
// OCG keys start with `OCG_KEY_PREFIX` (see `extract_ocg_name`), so this
// internal key can never alias a PDF layer, even during overprint removal or
// glyph merging.
const DIMENSION_PREFIX: char = '\0';
/// Leads every OCG layer key, so no OCG, whatever its name (`0` included),
/// shares a key with unlayered content, whose key is the bare `0`.
const OCG_KEY_PREFIX: char = '\u{2}';
/// Base layer name for an OCG whose name has no character legal in a layer
/// name; each such OCG still gets its own layer through the usual suffix.
const NAMELESS_OCG_LAYER: &str = "PDF-OCG";

#[derive(Default)]
pub(crate) struct PdfMaterialization {
    pub capture_images: bool,
    pub image_byte_budget: Option<usize>,
    pub image_seen_keys: Option<Arc<HashSet<PathBuf>>>,
    pub separate_dimensions: bool,
    pub preserve_coincident_lines: bool,
    pub use_source_identity: bool,
    pub recover_placements: bool,
}

pub(crate) const PT_TO_MM: f64 = 25.4 / 72.0;
const UNITS_PER_EM_F64: f64 = 1000.0;
const FLATTEN_TOL_PAPER_MM: f64 = 0.05;
/// Physical paper-space stroke span (mm) characteristic of stroked CAD/SHX lettering.
const GLYPH_STROKE_MIN_MM: f64 = 0.05;
const GLYPH_STROKE_MAX_MM: f64 = 8.0;
/// Dimensionless readable-text-runs per glyph-sized stroke threshold below which a vector
/// drawing is suspected of having its annotations outlined as raw vector strokes.
const STROKED_TEXT_MAX_RATIO: f64 = 0.002;
/// Fraction of page area covered by raster imagery above which a sheet is flagged as having a
/// scanned raster underlay (to catch hybrid "scan + vector stamp/border" PDFs).
const HYBRID_RASTER_COVERAGE_THRESHOLD: f64 = 0.50;

pub(crate) use cad_scene_ir::doc_loader::{PdfIngestOutcome, PdfLoadScope};

/// What a decoded PDF page holds, judged from what the interpreter painted (#919).
///
/// A page that paints nothing and a page whose only paint the importer cannot represent both
/// decode to zero vectors, zero text runs and zero images, yet only the first is truly blank.
/// Writing either as a zero-entity DWG/DXF and reporting `ok` hides the outcome until a later
/// render fails with `EMPTY_DRAWING`, so every materializing caller classifies the page first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PdfPageContent {
    /// At least one vector path or text run was decoded (raster underlays may sit beneath).
    Drawing,
    /// Raster imagery only: a scanned sheet that belongs to a multimodal VLM, not CAD.
    RasterOnly,
    /// Paint was seen but none of it could be materialized: unsupported shadings or tiling
    /// patterns, unmappable glyphs, or an exhausted entity budget. Not blank.
    Unmaterialized,
    /// Nothing visible was painted: an empty content stream, or paint that is invisible,
    /// fully transparent or clipped away entirely (ISO 32000-2 §8.5.4, §9.3.6, §11).
    Blank,
}

impl PdfPageContent {
    /// Classify one page (or, for read-only ingestion, a whole book) from its decode counters.
    pub(crate) fn classify(
        vector_entities: usize,
        text_entities: usize,
        raster_images: usize,
        unsupported_paints: usize,
        truncated_entities: bool,
    ) -> Self {
        if vector_entities > 0 || text_entities > 0 {
            Self::Drawing
        } else if raster_images > 0 {
            Self::RasterOnly
        } else if unsupported_paints > 0 || truncated_entities {
            Self::Unmaterialized
        } else {
            Self::Blank
        }
    }

    /// Scanned sheet with raster imagery only. The single definition every `is_raster_only`
    /// flag derives from; `Copy`, so it stays readable after the decoded document has been moved
    /// out of its outcome.
    pub(crate) const fn is_raster_only(self) -> bool {
        matches!(self, Self::RasterOnly)
    }

    /// Stable wire name reported as `page_content` by `cad.importPdf`.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Drawing => "drawing",
            Self::RasterOnly => "raster_only",
            Self::Unmaterialized => "unmaterialized",
            Self::Blank => "blank",
        }
    }
}

/// Scale policy for explicit single-page PDF materialization (`cad.importPdf`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PdfScaleMode {
    /// Apply detected sheet scale if unambiguous and non-NTS (`$INSUNITS = 4`), else paper mm (`0`).
    Auto,
    /// Preserve exact 1:1 paper-space millimetres (`$INSUNITS = 0`).
    Paper,
    /// Apply an explicit caller-supplied scale multiplier (`$INSUNITS = 4`).
    Fixed(f64),
}

/// Keep exported scale hints inside the same range accepted by cad.importPdf.
pub(crate) fn valid_import_scale(scale: f64) -> bool {
    scale > 0.0 && scale <= 1_000_000.0
}

/// Result of decoding a single PDF page into a fresh `*Model_Space` `AC1027` `CadDocument`.
#[derive(Debug)]
pub(crate) struct PdfExportOutcome {
    pub area_data: Option<Vec<u8>>,
    pub doc: CadDocument,
    pub placement_paths: HashMap<u128, Vec<u128>>,
    pub page_1based: usize,
    pub page_count: usize,
    pub page_size_mm: [f64; 2],
    pub vector_entities: usize,
    pub text_entities: usize,
    pub source_entities: usize,
    pub raster_images: usize,
    pub raster_coverage_ratio: f64,
    pub has_raster_underlay: bool,
    /// Content class of the source page as decoded, before any recovery pass (#919).
    pub page_content: PdfPageContent,
    pub stroked_text_suspected: bool,
    pub unsupported_shadings: usize,
    pub unsupported_patterns: usize,
    pub skipped_unmapped_glyphs: usize,
    /// Clip operations or clipped paints that exceeded the exact-clip budget and were
    /// approximated by their bounding box (#896); 0 means every clip was applied exactly.
    pub approximate_clips: usize,
    pub scale_ratio: Option<f64>,
    pub scale_source: &'static str,
    pub is_nts: bool,
    pub truncated_entities: bool,
    pub coord_scale: f64,
    pub images: Vec<crate::pdf_images::RawRasterImage>,
    pub skipped_raster_images: usize,
    pub dimension_layer: Option<String>,
    pub entity_stream_order: Vec<(acadrust::Handle, usize)>,
}

impl PdfExportOutcome {
    /// Scanned sheet with raster imagery only; derived from [`Self::page_content`] so the two
    /// can never disagree.
    pub(crate) fn is_raster_only(&self) -> bool {
        self.page_content.is_raster_only()
    }
}

#[derive(Debug, Clone)]
enum RawGeom {
    Line {
        p0: [f64; 2],
        p1: [f64; 2],
    },
    Polyline {
        pts: Vec<[f64; 2]>,
        closed: bool,
    },
    BulgePolyline {
        pts: Vec<[f64; 2]>,
        bulges: Vec<f64>,
        closed: bool,
    },
    Circle {
        center: [f64; 2],
        radius: f64,
    },
    Arc {
        center: [f64; 2],
        radius: f64,
        start_rad: f64,
        end_rad: f64,
    },
    Ellipse {
        center: [f64; 2],
        major_axis: [f64; 2],
        ratio: f64,
        start_param: f64,
        end_param: f64,
    },
    Spline {
        control_points: Vec<[f64; 2]>,
        knots: Vec<f64>,
        closed: bool,
    },
    SolidHatch {
        loops: Vec<Vec<[f64; 2]>>,
    },
    GradientHatch {
        loops: Vec<Vec<[f64; 2]>>,
        spec: crate::pdf_patterns::PdfGradientSpec,
    },
    PatternHatch {
        loops: Vec<Vec<[f64; 2]>>,
        lines: Vec<crate::pdf_patterns::PdfPatternLineSpec>,
    },
    /// Zero-length stroked subpath with `Cap::Round` and positive line width
    /// (ISO 32000-2 §8.5.3.2): rendered as an exact filled circle (AutoCAD `DONUT`).
    RoundDot {
        center: [f64; 2],
        diameter: f64,
    },
}

// Keep one reference per path/glyph. Untagged pages need no origin allocations.
// Arc equality and hashing compare values, including across repeated BDC spans.
type Source = Option<Arc<PaintOrigin>>;

#[derive(Debug, Clone)]
struct RawPathEntity {
    source: Source,
    geom: RawGeom,
    layer: String,
    rgb: Option<[u8; 3]>,
    alpha: u8,
    lineweight_mm: Option<f64>,
    dashed: bool,
    is_fill_only: bool,
    stream_seq: usize,
}

#[derive(Debug, Clone, Copy)]
struct PathDrawStyle {
    rgb: Option<[u8; 3]>,
    alpha: u8,
    lineweight_mm: Option<f64>,
    dashed: bool,
    is_fill_only: bool,
}

#[derive(Debug, Clone)]
struct RawGlyph {
    source: Source,
    text: String,
    x_mm: f64,
    y_mm: f64,
    ux: f64,
    uy: f64,
    angle_rad: f64,
    /// `det(CTM * Tm) < 0`: the glyph's up axis is the right normal of its baseline (#1774).
    mirrored: bool,
    height_mm: f64,
    font_key: Option<u128>,
    width_factor: f64,
    adv_mm: f64,
    layer: String,
    rgb: Option<[u8; 3]>,
    alpha: u8,
    invisible_overlay: bool,
    stream_seq: usize,
}

#[derive(Debug, Clone)]
struct RawTextEntity {
    source: Source,
    text: String,
    x_mm: f64,
    y_mm: f64,
    cx_mm: f64,
    cy_mm: f64,
    height_mm: f64,
    width_factor: f64,
    angle_rad: f64,
    mirrored: bool,
    /// Run length along the baseline from `(x_mm, y_mm)`, in the same units.
    run_len_mm: f64,
    layer: String,
    rgb: Option<[u8; 3]>,
    alpha: u8,
    stream_seq: usize,
}

/// Left normal of the baseline `(ux, uy)` for upright text, right normal for mirrored text.
fn glyph_up_unit(ux: f64, uy: f64, mirrored: bool) -> (f64, f64) {
    if mirrored {
        (uy, -ux)
    } else {
        (-uy, ux)
    }
}

/// TEXT rotation and DXF 71 bits that draw a run with baseline angle `angle_rad` whose glyphs
/// are mirrored: upside down (`4`) when the baseline runs rightwards, else backward (`2`) with
/// the baseline turned around, so the rotation stays within a quarter turn of readable (#1774).
fn mirrored_text_pose(angle_rad: f64, mirrored: bool) -> (f64, i16) {
    const BACKWARD: i16 = 2;
    const UPSIDE_DOWN: i16 = 4;
    if !mirrored {
        (angle_rad, 0)
    } else if angle_rad.cos() >= -1e-9 {
        (angle_rad, UPSIDE_DOWN)
    } else {
        (angle_rad + PI, BACKWARD)
    }
}

/// Relative floor on `|det| / (|col0| * |col1|)` (the sine between the glyph axes) below which a
/// glyph matrix counts as not mirrored: a near-singular matrix must not flip on float noise.
const MIRROR_DET_REL_EPS: f64 = 1e-6;

/// `det(CTM * Tm) < 0` with a margin relative to both axis lengths; a degenerate axis or a
/// determinant within noise of zero reads as not mirrored (#1774).
fn is_mirrored_glyph_matrix(a: f64, b: f64, c: f64, d: f64, sx: f64, sy: f64) -> bool {
    if !(sx > 1e-9 && sy > 1e-9) {
        return false;
    }
    let det = (a * UNITS_PER_EM_F64) * (d * UNITS_PER_EM_F64) - (b * UNITS_PER_EM_F64) * (c * UNITS_PER_EM_F64);
    det.is_finite() && det < -MIRROR_DET_REL_EPS * sx * sy
}

/// Middle of a mirrored run's true ink (half the run along its baseline, half the cap height
/// on the glyph up side), in the page units of `x_mm`; `None` for upright text (#1774).
fn mirrored_text_ink_center(rt: &RawTextEntity) -> Option<[f64; 2]> {
    if !rt.mirrored {
        return None;
    }
    let (ux, uy) = (rt.angle_rad.cos(), rt.angle_rad.sin());
    let (vx, vy) = glyph_up_unit(ux, uy, true);
    let (half_run, half_h) = (0.5 * rt.run_len_mm, 0.5 * rt.height_mm);
    let p = [rt.x_mm + ux * half_run + vx * half_h, rt.y_mm + uy * half_run + vy * half_h];
    (p[0].is_finite() && p[1].is_finite()).then_some(p)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GlyphRunSig {
    transform_bits: [u64; 6],
    glyph_count: usize,
    first_char_code: u32,
}

impl GlyphRunSig {
    fn from_run(transform: Affine, glyph_run: &GlyphRun<'_, '_>) -> Self {
        let coeffs = transform.as_coeffs();
        let mut count = 0usize;
        let mut first = 0u32;
        for g in glyph_run.glyphs() {
            if count == 0 {
                first = g.char_code();
            }
            count += 1;
        }
        Self {
            transform_bits: [
                coeffs[0].to_bits(),
                coeffs[1].to_bits(),
                coeffs[2].to_bits(),
                coeffs[3].to_bits(),
                coeffs[4].to_bits(),
                coeffs[5].to_bits(),
            ],
            glyph_count: count,
            first_char_code: first,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RoundDotKey {
    layer: String,
    rgb: Option<[u8; 3]>,
    alpha: u8,
    x_bits: u64,
    y_bits: u64,
    d_bits: u64,
}

impl RoundDotKey {
    #[inline]
    fn norm_bits(v: f64) -> u64 {
        if v == 0.0 { 0.0_f64.to_bits() } else { v.to_bits() }
    }

    fn new(layer: &str, rgb: Option<[u8; 3]>, alpha: u8, center: [f64; 2], diameter: f64) -> Self {
        Self {
            layer: layer.to_string(),
            rgb,
            alpha,
            x_bits: Self::norm_bits(center[0]),
            y_bits: Self::norm_bits(center[1]),
            d_bits: Self::norm_bits(diameter),
        }
    }
}

/// Bit-exact deduplication key for coincident `LINE` segments between opaque occluders
/// (`SolidHatch` / `RasterImage`). Solid lines canonicalize endpoint order; dashed lines
/// preserve `(p0, p1)` direction because dash phase starts at `p0`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ExactLineKey {
    layer: String,
    rgb: Option<[u8; 3]>,
    alpha: u8,
    lw_bits: Option<u64>,
    dashed: bool,
    p0_bits: [u64; 2],
    p1_bits: [u64; 2],
}

impl ExactLineKey {
    fn new(layer: &str, style: PathDrawStyle, p0: [f64; 2], p1: [f64; 2]) -> Self {
        let (a, b) = if !style.dashed
            && p1[0]
                .total_cmp(&p0[0])
                .then_with(|| p1[1].total_cmp(&p0[1]))
                .is_lt()
        {
            (p1, p0)
        } else {
            (p0, p1)
        };
        Self {
            layer: layer.to_string(),
            rgb: style.rgb,
            alpha: style.alpha,
            lw_bits: style.lineweight_mm.map(RoundDotKey::norm_bits),
            dashed: style.dashed,
            p0_bits: [RoundDotKey::norm_bits(a[0]), RoundDotKey::norm_bits(a[1])],
            p1_bits: [RoundDotKey::norm_bits(b[0]), RoundDotKey::norm_bits(b[1])],
        }
    }
}

struct PdfVectorCollector<'b> {
    preserve_area_vertices: bool,
    page_bbox_mm: Rect,
    page_area_mm2: f64,
    local_budget_remaining: usize,
    shared_budget: Option<&'b AtomicUsize>,
    prop_ocg_names: HashMap<Vec<u8>, String>,
    ocg_stack: Vec<Option<String>>,
    separate_dimensions: bool,
    dimension_depth: Option<usize>,
    use_source_identity: bool,
    source: Source,
    source_depth: Option<usize>,
    source_error: Option<&'static str>,
    preserve_coincident_lines: bool,
    unmatched_end: bool,
    clip_stack: Vec<ClipRegion>,
    approximate_clips: usize,
    opacity_stack: Vec<f32>,
    paths: Vec<RawPathEntity>,
    seen_round_dots: HashMap<(Source, RoundDotKey), usize>,
    seen_lines: HashMap<(Source, ExactLineKey), usize>,
    occluders: Vec<(usize, Rect)>,
    glyphs: Vec<RawGlyph>,
    images: Vec<crate::pdf_images::RawRasterImage>,
    capture_images: bool,
    image_byte_budget: Option<usize>,
    image_seen_keys: Option<Arc<HashSet<PathBuf>>>,
    image_bytes_used: usize,
    image_reservations: Vec<cad_runtime::memory_budget::Reservation<'static>>,
    skipped_raster_images: usize,
    next_stream_seq: usize,
    short_strokes: usize,
    raster_images: usize,
    raster_area_mm2: f64,
    unsupported_shadings: usize,
    unsupported_patterns: usize,
    skipped_unmapped_glyphs: usize,
    last_fill_glyph_run: Option<GlyphRunSig>,
    truncated_entities: bool,
    curve_mode: PdfCurveMode,
    font_cap_ratios: HashMap<u128, f64>,
    descriptor_cap_ratios: HashMap<String, f64>,
    exact_font_caps: HashSet<u128>,
    probed_font_caps: HashSet<u128>,
    font_gid_to_unicode: HashMap<u128, HashMap<u32, char>>,
}

impl<'b> PdfVectorCollector<'b> {
    fn new(
        page_bbox_mm: Rect,
        page: &Page<'_>,
        max_paths: usize,
        shared_budget: Option<&'b AtomicUsize>,
    ) -> Self {
        let mut prop_ocg_names = HashMap::new();
        let props = &page.resources().properties;
        for key in props.keys() {
            if let Some(d) = props.get::<Dict<'_>>(key.clone()) {
                if let Some(name) = extract_ocg_name(&d) {
                    prop_ocg_names.insert(key.as_ref().to_vec(), name);
                }
            }
        }
        let mut descriptor_cap_ratios = HashMap::new();
        collect_font_descriptor_caps(&page.resources().fonts, &mut descriptor_cap_ratios);
        let area = (page_bbox_mm.width().abs() * page_bbox_mm.height().abs()).max(1.0);
        let initial_local = if shared_budget.is_some() { 0 } else { max_paths };
        Self {
            page_bbox_mm,
            page_area_mm2: area,
            local_budget_remaining: initial_local,
            shared_budget,
            prop_ocg_names,
            ocg_stack: Vec::new(),
            separate_dimensions: false,
            dimension_depth: None,
            use_source_identity: false,
            preserve_area_vertices: false,
            source: None,
            source_depth: None,
            source_error: None,
            preserve_coincident_lines: false,
            unmatched_end: false,
            clip_stack: Vec::new(),
            approximate_clips: 0,
            opacity_stack: Vec::new(),
            paths: Vec::new(),
            seen_round_dots: HashMap::new(),
            seen_lines: HashMap::new(),
            occluders: Vec::new(),
            glyphs: Vec::new(),
            images: Vec::new(),
            capture_images: false,
            image_byte_budget: None,
            image_seen_keys: None,
            image_bytes_used: 0,
            image_reservations: Vec::new(),
            skipped_raster_images: 0,
            next_stream_seq: 0,
            short_strokes: 0,
            raster_images: 0,
            raster_area_mm2: 0.0,
            unsupported_shadings: 0,
            unsupported_patterns: 0,
            skipped_unmapped_glyphs: 0,
            last_fill_glyph_run: None,
            truncated_entities: false,
            curve_mode: PdfCurveMode::Native,
            font_cap_ratios: HashMap::new(),
            descriptor_cap_ratios,
            exact_font_caps: HashSet::new(),
            probed_font_caps: HashSet::new(),
            font_gid_to_unicode: HashMap::new(),
        }
    }

    /// Atomically claim a small chunk from the shared multi-page entity budget so parallel
    /// `rayon` workers stop cooperatively the instant the document budget is reached.
    #[inline]
    fn try_claim_entity(&mut self) -> bool {
        if self.local_budget_remaining > 0 {
            self.local_budget_remaining -= 1;
            return true;
        }
        let Some(shared) = self.shared_budget else {
            self.truncated_entities = true;
            return false;
        };
        const CLAIM_CHUNK: usize = 256;
        let mut cur = shared.load(Ordering::Relaxed);
        loop {
            if cur == 0 {
                self.truncated_entities = true;
                return false;
            }
            let take = cur.min(CLAIM_CHUNK);
            match shared.compare_exchange_weak(
                cur,
                cur - take,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    self.local_budget_remaining = take - 1;
                    return true;
                }
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn is_budget_exhausted(&self) -> bool {
        if self.truncated_entities {
            return true;
        }
        if self.local_budget_remaining > 0 {
            return false;
        }
        self.shared_budget
            .is_some_and(|s| s.load(Ordering::Relaxed) == 0)
    }

    fn current_layer(&self) -> String {
        let name = self.ocg_stack.iter().rev().find_map(Option::as_deref).unwrap_or("0");
        if self.dimension_depth.is_some() {
            // Keep the original layer in all path and glyph deduplication keys.
            format!("{DIMENSION_PREFIX}{name}")
        } else {
            name.to_owned()
        }
    }

    /// hayro's initial transform maps the rotated crop box to page space.
    /// Each explicit clip narrows that page, including when the result is empty.
    fn current_clip(&self) -> Rect {
        self.clip_stack.last().map_or(self.page_bbox_mm, ClipRegion::bbox)
    }

    /// The exact clipping region (ISO 32000-2 §8.5.4); `current_clip` is its bounding box.
    fn current_region(&self) -> ClipRegion {
        self.clip_stack
            .last()
            .cloned()
            .unwrap_or_else(|| ClipRegion::from_rect(self.page_bbox_mm))
    }

    fn note_approximate_clips(&mut self, n: usize) {
        self.approximate_clips = self.approximate_clips.saturating_add(n);
    }

    #[inline]
    fn current_opacity(&self) -> f32 {
        *self.opacity_stack.last().unwrap_or(&1.0)
    }

    fn push_geom(&mut self, geom: RawGeom, style: PathDrawStyle) {
        let layer = self.current_layer();
        let geom_bb = raw_geom_bbox(&geom);
        let dedup_key = match &geom {
            RawGeom::RoundDot { center, diameter } => {
                let dot = RoundDotKey::new(&layer, style.rgb, style.alpha, *center, *diameter);
                let key = (self.source.clone(), dot);
                if let Some(&prev_seq) = self.seen_round_dots.get(&key) {
                    if !self.is_occluded_since(prev_seq, geom_bb) {
                        return;
                    }
                }
                Some((Some(key), None))
            }
            // DWG projected edges can coincide in XY even when they belong
            // to different objects. Do not infer multiplicity from distance.
            RawGeom::Line { p0, p1 } if !self.preserve_coincident_lines => {
                let key = (self.source.clone(), ExactLineKey::new(&layer, style, *p0, *p1));
                if let Some(&prev_seq) = self.seen_lines.get(&key) {
                    if !self.is_occluded_since(prev_seq, geom_bb) {
                        return;
                    }
                }
                Some((None, Some(key)))
            }
            _ => None,
        };
        if !self.try_claim_entity() {
            return;
        }
        let seq = self.next_stream_seq;
        self.next_stream_seq = self.next_stream_seq.saturating_add(1);
        if let Some((dot_key, line_key)) = dedup_key {
            if let Some(k) = dot_key {
                self.seen_round_dots.insert(k, seq);
            }
            if let Some(k) = line_key {
                self.seen_lines.insert(k, seq);
            }
        } else if matches!(geom, RawGeom::SolidHatch { .. }) && style.alpha == 255 {
            if let Some(bb) = geom_bb {
                self.occluders.push((seq, bb));
            }
        }
        self.short_strokes = self.short_strokes.saturating_add(count_glyph_sized_strokes(&geom));
        self.paths.push(RawPathEntity {
            source: self.source.clone(),
            geom,
            layer,
            rgb: style.rgb,
            alpha: style.alpha,
            lineweight_mm: style.lineweight_mm,
            dashed: style.dashed,
            is_fill_only: style.is_fill_only,
            stream_seq: seq,
        });
    }

    fn resolve_glyph_paint(
        &self,
        paint: &Paint<'_>,
        draw_mode: &DrawMode,
    ) -> Option<(Option<[u8; 3]>, u8, bool)> {
        let rgba = paint_rgba(paint);
        let rgb = rgba.map(|c| [c[0], c[1], c[2]]);
        // 3 Tr is explicitly searchable even inside a transparent group. Its
        // position gives no authority to erase overlapping drawing geometry.
        if matches!(draw_mode, DrawMode::Invisible) {
            let text_span = self.source.as_ref().is_some_and(|source| {
                matches!(source.kind, "TEXT" | "MTEXT" | "ATTRIB" | "ATTDEF")
            });
            return Some((rgb, 255, text_span));
        }
        let alpha = rgba.map_or(255, |c| c[3]);
        let eff = combine_opacity_u8(alpha, self.current_opacity());
        if eff != 0 {
            return Some((rgb, eff, false));
        }
        // Our SHX exporter paints strokes followed by a transparent search
        // layer in the same marked text primitive. A bare ca=0 is not SHX.
        let source = self.source.as_ref()?;
        let path = self.paths.last()?;
        (alpha == 0 && self.current_opacity() > 0.0
            && matches!(draw_mode, DrawMode::Fill(_))
            && matches!(source.kind, "TEXT" | "MTEXT" | "ATTRIB" | "ATTDEF")
            && !path.is_fill_only
            && Arc::ptr_eq(source, path.source.as_ref()?))
            .then_some((rgb, 255, true))
    }

    fn observe_outline_font_cap(
        &mut self,
        og: &hayro_interpret::font::OutlineGlyph,
        text_str: &str,
    ) -> u128 {
        let fk = og.identifier().font_key();
        if self.probed_font_caps.insert(fk) {
            if let Some(fd) = og.font_data() {
                if let Some(r) =
                    crate::lazy_font::LazyFont::cap_height_ratio_from_bytes((*fd.data).as_ref())
                {
                    self.font_cap_ratios.insert(fk, r);
                    self.exact_font_caps.insert(fk);
                } else if let Some(r) = fd
                    .postscript_name
                    .as_deref()
                    .map(normalize_ps_font_key)
                    .and_then(|k| self.descriptor_cap_ratios.get(&k).copied())
                {
                    self.font_cap_ratios.insert(fk, r);
                }
            }
        }
        if !self.exact_font_caps.contains(&fk) {
            if let Some(ch) = text_str.chars().next().filter(|_| text_str.chars().count() == 1) {
                if matches!(
                    ch,
                    'A' | 'B' | 'D' | 'E' | 'F' | 'H' | 'I' | 'K' | 'L' | 'M' | 'N' | 'P' | 'R'
                        | 'T' | 'V' | 'W' | 'X' | 'Y' | 'Z'
                ) {
                    let bb = og.outline().bounding_box();
                    let ratio = bb.height() / UNITS_PER_EM_F64;
                    if ratio.is_finite() && (0.45..=0.95).contains(&ratio) {
                        self.font_cap_ratios.insert(fk, ratio);
                        self.exact_font_caps.insert(fk);
                    }
                }
            }
        }
        fk
    }

    fn resolve_glyph_text(&mut self, g: &Glyph<'_>) -> Option<String> {
        glyph_text(g.as_unicode(), g.char_code(), || {
            let Glyph::Outline(og) = g else {
                return None;
            };
            let gid = og.glyph_id();
            if gid == hayro_interpret::font::GlyphId::NOTDEF {
                return None;
            }
            let fd = og.font_data()?;
            self.font_gid_to_unicode
                .entry(fd.cache_key)
                .or_insert_with(|| build_gid_to_unicode_map((*fd.data).as_ref()))
                .get(&gid.to_u32())
                .copied()
        })
    }

    /// True when any opaque `SolidHatch` emitted strictly after `prev_seq` intersects `bb`.
    fn is_occluded_since(&self, prev_seq: usize, bb: Option<Rect>) -> bool {
        let Some(bb) = bb else {
            return true;
        };
        self.occluders
            .iter()
            .rev()
            .take_while(|(occ_seq, _)| *occ_seq > prev_seq)
            .any(|(_, occ)| {
                bb.x0 <= occ.x1 && bb.x1 >= occ.x0 && bb.y0 <= occ.y1 && bb.y1 >= occ.y0
            })
    }
}

fn raw_geom_bbox(geom: &RawGeom) -> Option<Rect> {
    match geom {
        RawGeom::Line { p0, p1 } => {
            Some(Rect::new(p0[0].min(p1[0]), p0[1].min(p1[1]), p0[0].max(p1[0]), p0[1].max(p1[1])))
        }
        RawGeom::RoundDot { center, diameter } => {
            let r = diameter * 0.5;
            Some(Rect::new(center[0] - r, center[1] - r, center[0] + r, center[1] + r))
        }
        RawGeom::SolidHatch { loops } => {
            let (mut x0, mut y0, mut x1, mut y1) =
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for lp in loops {
                for p in lp {
                    x0 = x0.min(p[0]);
                    y0 = y0.min(p[1]);
                    x1 = x1.max(p[0]);
                    y1 = y1.max(p[1]);
                }
            }
            (x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite())
                .then_some(Rect::new(x0, y0, x1, y1))
        }
        _ => None,
    }
}

fn is_unmapped_char(ch: char) -> bool {
    matches!(
        ch,
        char::REPLACEMENT_CHARACTER
            | '\u{E000}'..='\u{F8FF}'
            | '\u{F0000}'..='\u{FFFFD}'
            | '\u{100000}'..='\u{10FFFD}'
    )
}

/// ToUnicode may expand one glyph into several characters. Keep a valid
/// mapping intact and consult the font only if the whole mapping is unusable.
fn glyph_text(
    mapped: Option<BfString>,
    code: u32,
    from_gid: impl FnOnce() -> Option<char>,
) -> Option<String> {
    let missing = mapped.is_none();
    match mapped {
        Some(BfString::Char(c)) if !is_unmapped_char(c) => return Some(c.to_string()),
        Some(BfString::String(s)) if !s.chars().any(is_unmapped_char) => return Some(s),
        _ => {}
    }
    // A bad explicit mapping provides no evidence that the PDF character
    // code is ASCII. Preserve the legacy ASCII fallback only for absent entries.
    if let Some(ch) = from_gid() {
        return Some(ch.to_string());
    }
    if missing && (0x20..=0x7E).contains(&code) {
        return char::from_u32(code).map(|ch| ch.to_string());
    }
    None
}

fn build_gid_to_unicode_map(bytes: &[u8]) -> HashMap<u32, char> {
    use skrifa::MetadataProvider;
    use std::collections::hash_map::Entry;
    let Ok(font) = skrifa::FontRef::from_index(bytes, 0) else {
        return HashMap::new();
    };
    let charmap = font.charmap();
    if !charmap.has_map() || charmap.is_symbol() {
        return HashMap::new();
    }
    let mut out: HashMap<u32, char> = HashMap::new();
    for (cp, gid) in charmap.mappings() {
        let gid_u32 = gid.to_u32();
        if gid_u32 == 0 {
            continue;
        }
        let Some(ch) = char::from_u32(cp) else {
            continue;
        };
        if ch.is_control() || is_unmapped_char(ch) {
            continue;
        }
        match out.entry(gid_u32) {
            Entry::Vacant(e) => {
                e.insert(ch);
            }
            Entry::Occupied(mut e) => {
                if ch < *e.get() {
                    *e.get_mut() = ch;
                }
            }
        }
    }
    out
}

/// Count paper-space sub-segments whose physical length sits in the CAD lettering stroke band.
fn count_glyph_sized_strokes(geom: &RawGeom) -> usize {
    match geom {
        RawGeom::Line { p0, p1 } => {
            let len = (p1[0] - p0[0]).hypot(p1[1] - p0[1]);
            usize::from((GLYPH_STROKE_MIN_MM..=GLYPH_STROKE_MAX_MM).contains(&len))
        }
        RawGeom::Polyline { pts, closed } => {
            let mut count = 0usize;
            for w in pts.windows(2) {
                let len = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
                if (GLYPH_STROKE_MIN_MM..=GLYPH_STROKE_MAX_MM).contains(&len) {
                    count += 1;
                }
            }
            if *closed && pts.len() >= 3 {
                let first = pts[0];
                let last = pts[pts.len() - 1];
                let len = (first[0] - last[0]).hypot(first[1] - last[1]);
                if (GLYPH_STROKE_MIN_MM..=GLYPH_STROKE_MAX_MM).contains(&len) {
                    count += 1;
                }
            }
            count
        }
        RawGeom::Circle { radius, .. } => {
            let diam = 2.0 * *radius;
            usize::from((GLYPH_STROKE_MIN_MM..=GLYPH_STROKE_MAX_MM).contains(&diam))
        }
        RawGeom::Arc { radius, start_rad, end_rad, .. } => {
            let sweep = (end_rad - start_rad).rem_euclid(TAU);
            let arc_len = radius * sweep;
            usize::from((GLYPH_STROKE_MIN_MM..=GLYPH_STROKE_MAX_MM).contains(&arc_len))
        }
        RawGeom::BulgePolyline { pts, closed, .. } => {
            let mut count = 0usize;
            for w in pts.windows(2) {
                let len = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
                if (GLYPH_STROKE_MIN_MM..=GLYPH_STROKE_MAX_MM).contains(&len) {
                    count += 1;
                }
            }
            if *closed && pts.len() >= 3 {
                let len = (pts[0][0] - pts[pts.len() - 1][0]).hypot(pts[0][1] - pts[pts.len() - 1][1]);
                if (GLYPH_STROKE_MIN_MM..=GLYPH_STROKE_MAX_MM).contains(&len) {
                    count += 1;
                }
            }
            count
        }
        RawGeom::Ellipse { .. }
        | RawGeom::Spline { .. }
        | RawGeom::SolidHatch { .. }
        | RawGeom::GradientHatch { .. }
        | RawGeom::PatternHatch { .. }
        | RawGeom::RoundDot { .. } => 0,
    }
}

/// Map a decoded OCG name onto a valid extended LAYER record name: the illegal
/// set and the UTF-16 length limit are the ones `audit --spec` enforces on the
/// output, so an OCG such as `A,B` never yields a layer the audit flags.
fn sanitize_layer_name(raw: &str) -> Option<String> {
    use crate::writeback::spec_audit::{is_illegal_symbol_char, SYMBOL_LEN_EXTNAMES};
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| if is_illegal_symbol_char(c) { '_' } else { c })
        .collect();
    let mut units = 0;
    let bounded: String = cleaned
        .trim_matches(|c: char| c == '_' || c.is_whitespace())
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= SYMBOL_LEN_EXTNAMES
        })
        .collect();
    let name = bounded.trim_end();
    (!name.is_empty()).then(|| name.to_owned())
}

/// Layer names for the layer keys of one import, shared by all of its pages so
/// an OCG keeps one layer across them. Unlayered content keeps layer `0`, which
/// no OCG ever joins: an OCG named `0` becomes `0_2`, and one whose name has
/// nothing legal in it becomes `PDF-OCG` (`PDF-OCG_2`, ... for the next ones).
/// Distinct OCG names stay distinct layers even when sanitizing (`A,B` and
/// `A_B`) or the case-insensitive layer table (`Wall` and `WALL`) would fold
/// them together: the later one gets the `_2`, `_3`, ... suffix
/// `sanitize_cad_name` uses. Pages resolve in page order, so the suffixes are
/// deterministic.
struct PdfLayerNames {
    by_key: HashMap<String, String>,
    used: HashSet<String>,
}

impl Default for PdfLayerNames {
    fn default() -> Self {
        // Layer 0 belongs to unlayered content from the start.
        let used = HashSet::from([acadrust::tables::normalize_name("0")]);
        Self { by_key: HashMap::new(), used }
    }
}

impl PdfLayerNames {
    fn resolve(&mut self, key: &str) -> String {
        let Some(ocg) = key.strip_prefix(OCG_KEY_PREFIX) else {
            // Only unlayered content has a key without the OCG prefix.
            debug_assert_eq!(key, "0", "unprefixed PDF layer key");
            return "0".to_owned();
        };
        if let Some(name) = self.by_key.get(ocg) {
            return name.clone();
        }
        let base = sanitize_layer_name(ocg).unwrap_or_else(|| NAMELESS_OCG_LAYER.to_owned());
        let name = self.unique(base);
        self.by_key.insert(ocg.to_owned(), name.clone());
        name
    }

    fn unique(&mut self, base: String) -> String {
        use crate::writeback::spec_audit::SYMBOL_LEN_EXTNAMES;
        use acadrust::tables::normalize_name;
        if self.used.insert(normalize_name(&base)) {
            return base;
        }
        let mut n = 2usize;
        loop {
            let suffix = format!("_{n}");
            let mut units = suffix.len();
            let head: String = base
                .chars()
                .take_while(|c| {
                    units += c.len_utf16();
                    units <= SYMBOL_LEN_EXTNAMES
                })
                .collect();
            let candidate = format!("{}{suffix}", head.trim_end());
            if self.used.insert(normalize_name(&candidate)) {
                return candidate;
            }
            n += 1;
        }
    }
}

/// Replace every OCG key on `page` with its layer name, keeping the dimension marker.
fn resolve_layer_names(page: &mut DecodedPdfPage, names: &mut PdfLayerNames) {
    for layer in page.paths.iter_mut().map(|p| &mut p.layer)
        .chain(page.texts.iter_mut().map(|t| &mut t.layer))
        .chain(page.images.iter_mut().map(|i| &mut i.layer))
    {
        let marked = layer.starts_with(DIMENSION_PREFIX);
        let name = names.resolve(layer.strip_prefix(DIMENSION_PREFIX).unwrap_or(layer.as_str()));
        *layer = if marked { format!("{DIMENSION_PREFIX}{name}") } else { name };
    }
}

fn normalize_ps_font_key(raw: &str) -> String {
    let s = raw.trim().trim_start_matches('/');
    let s = if s.len() > 7
        && s.as_bytes()[6] == b'+'
        && s.as_bytes()[..6].iter().all(u8::is_ascii_uppercase)
    {
        &s[7..]
    } else {
        s
    };
    s.strip_suffix("-Identity-H")
        .or_else(|| s.strip_suffix("-Identity-V"))
        .unwrap_or(s)
        .to_string()
}

fn collect_font_descriptor_caps(fonts: &Dict<'_>, out: &mut HashMap<String, f64>) {
    let insert_name = |d: &Dict<'_>, key: &[u8], ratio: f64, map: &mut HashMap<String, f64>| {
        if let Some(name) = d.get::<Name<'_>>(key) {
            let norm = normalize_ps_font_key(&String::from_utf8_lossy(name.as_ref()));
            if !norm.is_empty() {
                map.insert(norm, ratio);
            }
        }
    };
    for key in fonts.keys() {
        let Some(fdict) = fonts.get::<Dict<'_>>(key.clone()) else {
            continue;
        };
        let desc_opt = fdict
            .get::<Array<'_>>(b"DescendantFonts")
            .and_then(|arr| arr.iter::<Dict<'_>>().next());
        let fd_opt = desc_opt
            .as_ref()
            .and_then(|df| df.get::<Dict<'_>>(b"FontDescriptor"))
            .or_else(|| fdict.get::<Dict<'_>>(b"FontDescriptor"));
        let Some(fd) = fd_opt else {
            continue;
        };
        let Some(cap_h) = fd.get::<f64>(b"CapHeight") else {
            continue;
        };
        let ascent = fd.get::<f64>(b"Ascent");
        if ascent.is_some_and(|a| cap_h >= a - 0.5) {
            // Reject synthesized OS/2 v1 CapHeight values copied verbatim from Ascent.
            continue;
        }
        let bbox_top = fd
            .get::<Array<'_>>(b"FontBBox")
            .and_then(|arr| arr.iter::<f64>().nth(3))
            .unwrap_or(1000.0);
        if bbox_top <= 1500.0 && cap_h.is_finite() && (450.0..=950.0).contains(&cap_h) {
            let ratio = cap_h / 1000.0;
            insert_name(&fdict, b"BaseFont", ratio, out);
            if let Some(df) = desc_opt.as_ref() {
                insert_name(df, b"BaseFont", ratio, out);
            }
            insert_name(&fd, b"FontName", ratio, out);
        }
    }
}

/// The key an OCG is layered by: `OCG_KEY_PREFIX` and its decoded name,
/// trimmed, even when no character of the name survives into a layer name.
/// OCGs share a layer only when their keys match; [`PdfLayerNames`] turns keys
/// into layer names. The prefix keeps every key apart from unlayered content
/// (`0`) and from the dimension marker, so a NUL inside the name needs no
/// escaping.
fn extract_ocg_name(dict: &Dict<'_>) -> Option<String> {
    let name = |d: &Dict<'_>| {
        let bytes = d.get::<PdfString<'_>>(NAME)?;
        let raw = decode_pdf_text_bytes(&bytes)?;
        Some(format!("{OCG_KEY_PREFIX}{}", raw.trim()))
    };
    name(dict).or_else(|| name(&dict.get::<Dict<'_>>(b"OCG")?))
}

fn decode_pdf_text_bytes(bytes: &[u8]) -> Option<String> {
    if let Some(data) = bytes.strip_prefix(b"\xFE\xFF") {
        // Preserve readable spans on either side of an unpaired surrogate.
        let units = data.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]));
        return Some(
            char::decode_utf16(units)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect(),
        );
    }
    // Some exporters omit the UTF-8 BOM. Only prefer that interpretation when
    // the entire unmarked string is valid multibyte UTF-8.
    if !bytes.is_ascii() && !bytes.starts_with(b"\xEF\xBB\xBF") {
        if let Ok(text) = std::str::from_utf8(bytes) {
            return Some(text.to_owned());
        }
    }
    lopdf::decode_text_string(&lopdf::Object::string_literal(bytes)).ok()
}

enum ResolvedPaint {
    Solid { rgb: [u8; 3], alpha: u8 },
    UnsupportedShading,
    UnsupportedTiling,
}

fn resolve_paint(paint: &Paint<'_>) -> ResolvedPaint {
    match paint {
        Paint::Color(c) => {
            let [r, g, b, a] = c.to_rgba().to_rgba8();
            ResolvedPaint::Solid {
                rgb: [r, g, b],
                alpha: a,
            }
        }
        Paint::Pattern(pat) => match &**pat {
            hayro_interpret::pattern::Pattern::Shading(_) => ResolvedPaint::UnsupportedShading,
            hayro_interpret::pattern::Pattern::Tiling(_) => ResolvedPaint::UnsupportedTiling,
        },
    }
}

fn paint_rgba(paint: &Paint<'_>) -> Option<[u8; 4]> {
    match resolve_paint(paint) {
        ResolvedPaint::Solid { rgb, alpha } => Some([rgb[0], rgb[1], rgb[2], alpha]),
        ResolvedPaint::UnsupportedShading | ResolvedPaint::UnsupportedTiling => None,
    }
}

#[inline]
fn combine_opacity_u8(paint_alpha: u8, group_opacity: f32) -> u8 {
    let g = if group_opacity.is_finite() {
        group_opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    (((paint_alpha as f32) / 255.0) * g * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8
}

fn affine_mean_scale(aff: Affine) -> f64 {
    let [a, b, c, d, _, _] = aff.as_coeffs();
    0.5 * (a.hypot(b) + c.hypot(d))
}

struct SubpathCtx<'a> {
    transform: Affine,
    clip: Rect,
    /// Exact non-rectangular clip region; `None` when `clip` is the exact clip.
    exact_clip: Option<&'a ClipRegion>,
    /// Fill rule of a filled path, used to intersect its area with `exact_clip`.
    fill_rule: ClipRule,
    /// Paints whose exact clipping exceeded the budget and fell back to `clip`.
    approximated: std::cell::Cell<usize>,
    is_fill_only: bool,
    is_white_fill: bool,
    page_area_mm2: f64,
    curve_mode: PdfCurveMode,
    line_cap: Cap,
    stroke_width_mm: Option<f64>,
}

/// Detect a zero-length PDF subpath in **pre-CTM user space**, including the exact
/// `p.x += 0.0001` nudge injected by `hayro-interpret` (`src/interpret/mod.rs:297`) when
/// `LineTo` matches `last_point`.
fn zero_length_subpath_anchor(raw_sp: &[PathEl]) -> Option<Point> {
    let PathEl::MoveTo(p0) = *raw_sp.first()? else {
        return None;
    };
    if raw_sp.len() < 2 {
        return None;
    }
    let nudged_x = p0.x + 0.0001;
    let all_at_anchor = raw_sp[1..].iter().all(|el| match *el {
        PathEl::ClosePath => true,
        PathEl::LineTo(p) => (p.x == p0.x || p.x == nudged_x) && p.y == p0.y,
        _ => false,
    });
    all_at_anchor.then_some(p0)
}

fn split_raw_and_transformed_subpaths(
    path: &BezPath,
    transform: Affine,
) -> Vec<(Vec<PathEl>, Vec<PathEl>)> {
    let mut subpaths: Vec<(Vec<PathEl>, Vec<PathEl>)> = Vec::new();
    let mut cur_raw: Vec<PathEl> = Vec::new();
    let mut cur_tr: Vec<PathEl> = Vec::new();
    for el in path.elements() {
        let tel = match *el {
            PathEl::MoveTo(p) => {
                if !cur_raw.is_empty() {
                    subpaths.push((std::mem::take(&mut cur_raw), std::mem::take(&mut cur_tr)));
                }
                PathEl::MoveTo(transform * p)
            }
            PathEl::LineTo(p) => PathEl::LineTo(transform * p),
            PathEl::QuadTo(p1, p2) => PathEl::QuadTo(transform * p1, transform * p2),
            PathEl::CurveTo(p1, p2, p3) => {
                PathEl::CurveTo(transform * p1, transform * p2, transform * p3)
            }
            PathEl::ClosePath => PathEl::ClosePath,
        };
        cur_raw.push(*el);
        cur_tr.push(tel);
    }
    if !cur_raw.is_empty() {
        subpaths.push((cur_raw, cur_tr));
    }
    subpaths
}

fn fitted_to_raw(c: FittedCurve) -> RawGeom {
    match c {
        FittedCurve::Circle { center, radius } => RawGeom::Circle { center, radius },
        FittedCurve::Arc { center, radius, start_rad, end_rad } => {
            RawGeom::Arc { center, radius, start_rad, end_rad }
        }
        FittedCurve::Ellipse { center, major_axis, ratio, start_param, end_param } => {
            RawGeom::Ellipse { center, major_axis, ratio, start_param, end_param }
        }
        FittedCurve::Spline { control_points, knots, closed } => {
            RawGeom::Spline { control_points, knots, closed }
        }
        FittedCurve::BulgePolyline { pts, bulges, closed } => {
            RawGeom::BulgePolyline { pts, bulges, closed }
        }
    }
}

fn adaptive_flatten_tol(bb: Rect) -> f64 {
    let diag = bb.width().hypot(bb.height());
    if diag.is_finite() && diag > 0.0 {
        (diag * 0.002).clamp(1e-6, FLATTEN_TOL_PAPER_MM)
    } else {
        FLATTEN_TOL_PAPER_MM
    }
}

fn flatten_bez_points(bez: &BezPath, tol: f64) -> Vec<[f64; 2]> {
    flatten_with_spacing(bez, tol, (tol * 0.002).max(1e-7))
}

fn flatten_with_spacing(bez: &BezPath, tol: f64, dedup_eps: f64) -> Vec<[f64; 2]> {
    let mut pts = Vec::new();
    kurbo::flatten(bez.elements().iter().copied(), tol, |el| match el {
        PathEl::MoveTo(p) | PathEl::LineTo(p) => {
            let pt = [p.x, p.y];
            if pts
                .last()
                .is_none_or(|prev: &[f64; 2]| (prev[0] - pt[0]).hypot(prev[1] - pt[1]) > dedup_eps)
            {
                pts.push(pt);
            }
        }
        _ => {}
    });
    pts
}

// Evidence exports contain closed, linear fills. Check their actual vertex
// sequence before display-oriented dedup removes collapsed spikes or corners.
fn evidence_fill(path: &BezPath, ctx: &SubpathCtx) -> Option<RawGeom> {
    if ctx.exact_clip.is_some() || !matches!(ctx.fill_rule, ClipRule::EvenOdd) {
        return None;
    }
    let mut loops = Vec::new();
    for (_, subpath) in split_raw_and_transformed_subpaths(path, ctx.transform) {
        let [PathEl::MoveTo(first), lines @ .., PathEl::ClosePath] = subpath.as_slice() else {
            return None;
        };
        let mut ring = vec![[first.x, first.y]];
        for el in lines {
            let PathEl::LineTo(p) = el else { return None };
            ring.push([p.x, p.y]);
        }
        if ring.first() == ring.last() {
            ring.pop();
        }
        if ring.len() < 3 || ring.iter().any(|p| !ctx.clip.contains((p[0], p[1]))) {
            return None;
        }
        loops.push(ring);
    }
    (!loops.is_empty()).then_some(RawGeom::SolidHatch { loops })
}

fn convert_subpaths(path: &BezPath, ctx: &SubpathCtx) -> Vec<RawGeom> {
    let subpaths = split_raw_and_transformed_subpaths(path, ctx.transform);
    if ctx.is_fill_only {
        let mut loops: Vec<Vec<[f64; 2]>> = Vec::new();
        for (raw_sp, sp) in subpaths {
            if sp.len() < 2 || zero_length_subpath_anchor(&raw_sp).is_some() {
                continue;
            }
            let bez = BezPath::from_vec(sp);
            let bb = bez.bounding_box();
            if !bb.is_finite() || !ctx.clip.overlaps(bb) || bb.is_zero_area() {
                continue;
            }
            if ctx.is_white_fill && (bb.width() * bb.height()) >= ctx.page_area_mm2 * 0.70 {
                continue;
            }
            // Fill implicitly closes every subpath. A short closing edge is still an
            // edge, even when much smaller than the curve flattening tolerance.
            let tol = crate::pdf_clip::fill_flatten_tol(bez.elements(), adaptive_flatten_tol(bb));
            let mut pts = flatten_with_spacing(&bez, tol, 0.0);
            pts = if ctx.clip.contains_rect(bb) {
                crate::pdf_guard::dedup_closed_polygon(pts)
            } else {
                crate::pdf_guard::clip_polygon_rect(&pts, ctx.clip)
            };
            if pts.len() >= 3 && cad_kernel::geom2d::contour_signed_area(&pts).abs() > 0.0 {
                loops.push(pts);
            }
        }
        let loops = clip_fill_to_region(loops, ctx);
        return if loops.is_empty() {
            Vec::new()
        } else {
            vec![RawGeom::SolidHatch { loops }]
        };
    }

    let mut out = Vec::new();
    for (raw_sp, sp) in subpaths {
        if sp.len() < 2 {
            continue;
        }
        // ISO 32000-2 §8.5.3.2: zero-length stroked subpaths produce output only for round caps
        // (filled circle of diameter `line_width`); butt and projecting square caps emit nothing.
        if let Some(p0) = zero_length_subpath_anchor(&raw_sp) {
            if ctx.line_cap == Cap::Round {
                if let Some(d) = ctx.stroke_width_mm.filter(|d| d.is_finite() && *d > 0.0) {
                    let c_pt = ctx.transform * p0;
                    let in_clip = ctx.clip.overlaps(Rect::from_center_size(c_pt, (d, d)))
                        && ctx.exact_clip.is_none_or(|r| r.contains_point([c_pt.x, c_pt.y]));
                    if in_clip && c_pt.x.is_finite() && c_pt.y.is_finite() {
                        out.push(RawGeom::RoundDot {
                            center: [c_pt.x, c_pt.y],
                            diameter: d,
                        });
                    }
                }
            }
            continue;
        }
        let bez = BezPath::from_vec(sp.clone());
        let bb = bez.bounding_box();
        if !bb.is_finite() || !ctx.clip.overlaps(bb) || bb.width().max(bb.height()) < 1e-7 {
            continue;
        }
        let explicit_closed = sp.iter().any(|el| matches!(el, PathEl::ClosePath));
        if emit_region_clipped_stroke(&mut out, &bez, bb, explicit_closed, ctx) {
            continue;
        }
        let clipped_inside = ctx.clip.contains_rect(bb);
        let has_curves = sp
            .iter()
            .any(|el| matches!(el, PathEl::CurveTo(..) | PathEl::QuadTo(..)));

        if has_curves && clipped_inside {
            if let Some(c) = fit_circle_or_arc_exact(&sp, &bez, explicit_closed)
                .or_else(|| fit_ellipse_exact(&sp, &bez, explicit_closed))
            {
                out.push(fitted_to_raw(c));
                continue;
            }
            let general = match ctx.curve_mode {
                PdfCurveMode::Native => bez_to_clamped_cubic_splines(&sp, explicit_closed),
                PdfCurveMode::Biarc => {
                    bez_to_biarc_polyline(&sp, explicit_closed, BIARC_MAX_ERROR_PAPER_MM)
                        .into_iter()
                        .collect()
                }
            };
            if !general.is_empty() {
                out.extend(general.into_iter().map(fitted_to_raw));
                continue;
            }
        }
        let pts = flatten_bez_points(&bez, adaptive_flatten_tol(bb));
        emit_stroke(&mut out, pts, explicit_closed, (!clipped_inside).then_some(ctx.clip));
    }
    out
}

/// Intersect fill loops with a non-rectangular clip area under the fill's own rule (#896).
fn clip_fill_to_region(loops: Vec<Vec<[f64; 2]>>, ctx: &SubpathCtx<'_>) -> Vec<Vec<[f64; 2]>> {
    use crate::scene_ir::{resolve_fill_rule_rings, PathFillRule};
    let rule = match ctx.fill_rule {
        ClipRule::NonZero => PathFillRule::NonZero,
        ClipRule::EvenOdd => PathFillRule::EvenOdd,
    };
    // Resolve winding before any clip fast path. The resulting HATCH rings use parity.
    let loops = resolve_fill_rule_rings(loops, rule);
    let Some(region) = ctx.exact_clip else {
        return loops;
    };
    if loops.is_empty() {
        return loops;
    }
    let (loops, exact) = region.clip_fill_loops(loops, ClipRule::EvenOdd);
    if !exact {
        ctx.approximated.set(ctx.approximated.get().saturating_add(1));
    }
    loops
}

/// Exact-clip a stroked subpath against a non-rectangular clip region (#896): split it at
/// every boundary crossing and emit only the visible pieces, so holes and the gaps between
/// disjoint clip windows are never bridged. Returns `true` when the pieces (possibly none)
/// were emitted; `false` keeps the native rectangle path because the subpath is wholly visible
/// or the exact test exceeded its budget (then counted as an approximate clip).
fn emit_region_clipped_stroke(
    out: &mut Vec<RawGeom>,
    bez: &BezPath,
    bb: Rect,
    explicit_closed: bool,
    ctx: &SubpathCtx<'_>,
) -> bool {
    let Some(region) = ctx.exact_clip else {
        return false;
    };
    match region.rect_relation(bb) {
        RectRelation::Outside => return true,
        RectRelation::Inside => return false,
        RectRelation::Crossing => {}
    }
    let mut pts = flatten_bez_points(bez, adaptive_flatten_tol(bb));
    let closed = pts.len() >= 3
        && (explicit_closed
            || pts.first().zip(pts.last()).is_some_and(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) <= 1e-3));
    if closed {
        if let Some(&first) = pts.first() {
            if pts.last() != Some(&first) {
                pts.push(first);
            }
        }
    }
    match region.clip_polyline(&pts, closed) {
        StrokeCut::Unchanged => false,
        StrokeCut::Pieces(pieces) => {
            for piece in pieces {
                emit_stroke(out, piece, false, None);
            }
            true
        }
        StrokeCut::OverBudget => {
            ctx.approximated.set(ctx.approximated.get().saturating_add(1));
            false
        }
    }
}

fn emit_stroke(
    out: &mut Vec<RawGeom>,
    mut pts: Vec<[f64; 2]>,
    mut closed: bool,
    clip: Option<Rect>,
) {
    if pts.len() < 2 {
        return;
    }
    if pts.len() >= 3 {
        let first = pts[0];
        if let Some(&last) = pts.last() {
            if (first[0] - last[0]).hypot(first[1] - last[1]) <= 1e-3 {
                pts.pop();
                closed = true;
            }
        }
    }
    let Some(rect) = clip else {
        emit_points(out, pts, closed);
        return;
    };
    // Clip the original edges, including the closing edge. Polygon clipping would
    // create an extra stroke along the page border and change measured lengths.
    if closed && pts.len() >= 3 {
        pts.push(pts[0]);
    }
    for run in crate::pdf_guard::clip_polyline_rect(&pts, rect) {
        emit_points(out, run, false);
    }
}

fn emit_points(out: &mut Vec<RawGeom>, pts: Vec<[f64; 2]>, closed: bool) {
    if pts.len() == 2 {
        out.push(RawGeom::Line {
            p0: pts[0],
            p1: pts[1],
        });
    } else if pts.len() >= 3 {
        out.push(RawGeom::Polyline { pts, closed });
    }
}

impl<'b> PdfVectorCollector<'b> {
    /// Fill loops of a pattern-painted path intersected with the exact clip region (a full-page
    /// `sh` therefore yields exactly the clip area, holes and disjoint windows included).
    fn resolve_pattern_fill_loops(
        &mut self,
        path: &BezPath,
        transform: Affine,
        fill_rule: ClipRule,
    ) -> Vec<Vec<[f64; 2]>> {
        let region = self.current_region();
        let clip = region.bbox();
        let ctx = SubpathCtx {
            transform,
            clip,
            exact_clip: region.exact(),
            fill_rule,
            approximated: std::cell::Cell::new(0),
            is_fill_only: true,
            is_white_fill: false,
            page_area_mm2: self.page_area_mm2,
            curve_mode: self.curve_mode,
            line_cap: Cap::Butt,
            stroke_width_mm: None,
        };
        let loops = convert_subpaths(path, &ctx)
            .into_iter()
            .flat_map(|g| match g {
                RawGeom::SolidHatch { loops } => loops,
                _ => Vec::new(),
            })
            .collect();
        self.note_approximate_clips(ctx.approximated.get());
        loops
    }

    /// A coloured tile (ISO 32000-1 §8.7.3.3) paints every stroke in its own colour and opacity,
    /// while one HATCH carries one colour: emit one HATCH per run of consecutive strokes sharing
    /// an `(rgb, alpha)` over the same loops, in paint order, so red, blue, red keeps the second
    /// red above the blue, and drop only the fully transparent strokes.
    fn push_or_fuse_pattern_hatch(
        &mut self,
        mut loops: Vec<Vec<[f64; 2]>>,
        lines: Vec<crate::pdf_patterns::PdfPatternLineSpec>,
    ) {
        type Group = (Option<[u8; 3]>, u8, Vec<crate::pdf_patterns::PdfPatternLineSpec>);
        let mut groups: Vec<Group> = Vec::new();
        for ln in lines.into_iter().filter(|l| l.alpha != 0) {
            match groups.last_mut() {
                Some(g) if g.0 == ln.rgb && g.1 == ln.alpha => g.2.push(ln),
                _ => groups.push((ln.rgb, ln.alpha, vec![ln])),
            }
        }
        let last = groups.len().saturating_sub(1);
        for (i, (rgb, alpha, group)) in groups.into_iter().enumerate() {
            let group_loops = if i == last { std::mem::take(&mut loops) } else { loops.clone() };
            self.push_or_fuse_pattern_hatch_group(group_loops, rgb, alpha, group);
        }
    }

    fn push_or_fuse_pattern_hatch_group(
        &mut self,
        loops: Vec<Vec<[f64; 2]>>,
        rgb: Option<[u8; 3]>,
        alpha: u8,
        lines: Vec<crate::pdf_patterns::PdfPatternLineSpec>,
    ) {
        let layer = self.current_layer();
        if let Some(last) = self.paths.last_mut() {
            if last.layer == layer && last.rgb == rgb && last.alpha == alpha {
                if let RawGeom::PatternHatch {
                    loops: ref prev_loops,
                    lines: ref mut prev_lines,
                } = last.geom
                {
                    if prev_loops == &loops && prev_lines.len() + lines.len() <= 32 {
                        prev_lines.extend(lines);
                        return;
                    }
                }
            }
        }
        self.push_geom(
            RawGeom::PatternHatch { loops, lines },
            PathDrawStyle {
                rgb,
                alpha,
                lineweight_mm: None,
                dashed: false,
                is_fill_only: true,
            },
        );
    }

    fn handle_pattern_draw(
        &mut self,
        pat: &hayro_interpret::pattern::Pattern<'_>,
        path: &BezPath,
        transform: Affine,
        draw_mode: &DrawMode,
    ) {
        if matches!(draw_mode, DrawMode::Invisible) {
            return;
        }
        let fill_rule = match draw_mode {
            DrawMode::Fill(rule) | DrawMode::FillAndStroke(rule, _) => Some(ClipRule::from(*rule)),
            _ => None,
        };
        let is_fill = fill_rule.is_some();
        let fill_rule = fill_rule.unwrap_or(ClipRule::NonZero);
        match pat {
            hayro_interpret::pattern::Pattern::Shading(sp) => {
                let Some(spec) = is_fill
                    .then(|| crate::pdf_patterns::extract_pdf_gradient_spec(sp))
                    .flatten()
                else {
                    self.unsupported_shadings = self.unsupported_shadings.saturating_add(1);
                    return;
                };
                let alpha =
                    combine_opacity_u8(255, self.current_opacity() * sp.opacity.clamp(0.0, 1.0));
                if alpha == 0 {
                    return;
                }
                let loops = self.resolve_pattern_fill_loops(path, transform, fill_rule);
                if !loops.is_empty() {
                    self.push_geom(
                        RawGeom::GradientHatch { loops, spec },
                        PathDrawStyle {
                            rgb: None,
                            alpha,
                            lineweight_mm: None,
                            dashed: false,
                            is_fill_only: true,
                        },
                    );
                }
            }
            hayro_interpret::pattern::Pattern::Tiling(tp) => {
                let Some(lines) = is_fill
                    .then(|| {
                        crate::pdf_patterns::extract_tiling_pattern_lines(
                            tp,
                            self.current_opacity(),
                        )
                    })
                    .flatten()
                else {
                    self.unsupported_patterns = self.unsupported_patterns.saturating_add(1);
                    return;
                };
                let loops = self.resolve_pattern_fill_loops(path, transform, fill_rule);
                if !loops.is_empty() {
                    self.push_or_fuse_pattern_hatch(loops, lines);
                }
            }
        }
    }
}

// hayro's raster-oriented fill_path_impl turns paths with a nearly zero
// device extent into strokes before dispatch. Use one f32 ULP at 1 mm as
// the vector device unit. Power-of-two scaling is exact in both directions.
const DEVICE_TO_MM: Affine = Affine::scale(f32::EPSILON as f64);

impl Device<'_> for PdfVectorCollector<'_> {
    fn draw_path(&mut self, path: &BezPath, mut props: DrawProps<'_>, draw_mode: &DrawMode) {
        props.transform = DEVICE_TO_MM * props.transform;
        self.last_fill_glyph_run = None;
        let region = self.current_region();
        let clip = region.bbox();
        if clip.is_zero_area() {
            return;
        }
        if self.is_budget_exhausted() {
            self.truncated_entities = true;
            return;
        }
        if let Paint::Pattern(ref mut pat) = props.paint {
            use hayro_interpret::pattern::Pattern;
            let matrix = match pat.as_mut() {
                Pattern::Shading(shading) => &mut shading.matrix,
                Pattern::Tiling(tiling) => &mut tiling.matrix,
            };
            *matrix = DEVICE_TO_MM * *matrix;
            self.handle_pattern_draw(pat, path, props.transform, draw_mode);
            return;
        }
        let (rgb, eff_alpha) = match resolve_paint(&props.paint) {
            ResolvedPaint::Solid { alpha: 0, .. } => return,
            ResolvedPaint::Solid { rgb, alpha } => {
                let eff = combine_opacity_u8(alpha, self.current_opacity());
                if eff == 0 {
                    return;
                }
                (Some(rgb), eff)
            }
            ResolvedPaint::UnsupportedShading => {
                self.unsupported_shadings = self.unsupported_shadings.saturating_add(1);
                return;
            }
            ResolvedPaint::UnsupportedTiling => {
                self.unsupported_patterns = self.unsupported_patterns.saturating_add(1);
                return;
            }
        };
        if let DrawMode::Fill(rule) | DrawMode::FillAndStroke(rule, _) = draw_mode {
            let ctx = SubpathCtx {
                transform: props.transform,
                clip,
                exact_clip: region.exact(),
                fill_rule: ClipRule::from(*rule),
                approximated: std::cell::Cell::new(0),
                is_fill_only: true,
                is_white_fill: rgb.is_some_and(crate::pdf_guard::is_near_white_rgb),
                page_area_mm2: self.page_area_mm2,
                curve_mode: self.curve_mode,
                line_cap: Cap::Butt,
                stroke_width_mm: None,
            };
            let fills = if self.preserve_area_vertices && self.source.is_some()
                && ctx.exact_clip.is_none() {
                evidence_fill(path, &ctx).map_or_else(|| convert_subpaths(path, &ctx), |g| vec![g])
            } else {
                convert_subpaths(path, &ctx)
            };
            for g in fills {
                self.push_geom(
                    g,
                    PathDrawStyle {
                        rgb,
                        alpha: eff_alpha,
                        lineweight_mm: None,
                        dashed: false,
                        is_fill_only: true,
                    },
                );
            }
            self.note_approximate_clips(ctx.approximated.get());
        }
        if let DrawMode::Stroke(stroke) | DrawMode::FillAndStroke(_, stroke) = draw_mode {
            let lw = (stroke.line_width as f64) * affine_mean_scale(props.transform);
            let lw_opt = (lw.is_finite() && lw > 0.0).then_some(lw);
            let ctx = SubpathCtx {
                transform: props.transform,
                clip,
                exact_clip: region.exact(),
                fill_rule: ClipRule::NonZero,
                approximated: std::cell::Cell::new(0),
                is_fill_only: false,
                is_white_fill: false,
                page_area_mm2: self.page_area_mm2,
                curve_mode: self.curve_mode,
                line_cap: stroke.line_cap,
                stroke_width_mm: lw_opt,
            };
            for g in convert_subpaths(path, &ctx) {
                let is_dot = matches!(g, RawGeom::RoundDot { .. });
                self.push_geom(
                    g,
                    PathDrawStyle {
                        rgb,
                        alpha: eff_alpha,
                        lineweight_mm: if is_dot { None } else { lw_opt },
                        dashed: !is_dot && !stroke.dash_array.is_empty(),
                        is_fill_only: false,
                    },
                );
            }
            self.note_approximate_clips(ctx.approximated.get());
        }
    }

    /// ISO 32000-2 §8.5.4: the new clipping path is the intersection of the current one with
    /// the `W` (nonzero) / `W*` (even-odd) path, kept exactly; the rectangle is only its bounds.
    fn push_clip_path(&mut self, clip_path: &ClipPath) {
        let parent = self.current_region();
        let path = DEVICE_TO_MM * &clip_path.path;
        let bb = path.bounding_box();
        if !bb.is_finite() {
            self.clip_stack.push(parent);
            return;
        }
        let rings = crate::pdf_clip::flatten_clip_rings(&path, adaptive_flatten_tol(bb));
        let (region, exact) = parent.intersect_path(&rings, ClipRule::from(clip_path.fill));
        if !exact {
            self.note_approximate_clips(1);
        }
        self.clip_stack.push(region);
    }

    fn push_clip_rect(&mut self, rect: &Rect) {
        let parent = self.current_region();
        let rect = DEVICE_TO_MM.transform_rect_bbox(*rect);
        self.clip_stack.push(if rect.is_finite() { parent.intersect_rect(rect) } else { parent });
    }

    fn pop_clip(&mut self) {
        self.clip_stack.pop();
    }

    fn push_transparency_group(
        &mut self,
        opacity: f32,
        _: Option<SoftMask<'_>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
        let clamped = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let next = (self.current_opacity() * clamped).clamp(0.0, 1.0);
        self.opacity_stack.push(next);
    }

    fn pop_transparency_group(&mut self) {
        self.opacity_stack.pop();
    }

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, '_>,
        mut props: DrawProps<'_>,
        draw_mode: &DrawMode,
    ) {
        props.transform = DEVICE_TO_MM * props.transform;
        // NOTE: Intentionally keep `DrawMode::Invisible` (`3 Tr` in PDF) because AutoCAD
        // `DWG To PDF.pc3` exports SHX text as vector strokes plus an invisible searchable
        // Unicode text overlay (`3 Tr`) carrying room labels, dimensions, and scale notes.
        // For PDF `Tr=2`/`Tr=6` (`FillStroke`), `hayro-interpret` emits `Fill` immediately
        // followed by `Stroke` on the exact same run/transform; skip only that paired `Stroke`.
        let sig = GlyphRunSig::from_run(props.transform, glyph_run);
        match draw_mode {
            DrawMode::Fill(_) | DrawMode::FillAndStroke(_, _) => {
                self.last_fill_glyph_run = Some(sig);
            }
            DrawMode::Stroke(_) => {
                if self.last_fill_glyph_run.take() == Some(sig) {
                    return;
                }
            }
            DrawMode::Invisible => {
                self.last_fill_glyph_run = None;
            }
        }
        let Some((rgb, eff_alpha, invisible_overlay)) =
            self.resolve_glyph_paint(&props.paint, draw_mode)
        else {
            return;
        };
        let region = self.current_region();
        let clip = region.bbox();
        if clip.is_zero_area() {
            return;
        }
        let layer = self.current_layer();
        for g in glyph_run.glyphs() {
            let text_str = self.resolve_glyph_text(g);
            if text_str
                .as_ref()
                .is_some_and(|s| s.chars().all(char::is_control))
            {
                continue;
            }
            let full = props.transform * g.transform();
            let origin = full * Point::ZERO;
            if !origin.x.is_finite() || !origin.y.is_finite() {
                continue;
            }
            let [a, b, c, d, _, _] = full.as_coeffs();
            let sx = (a * UNITS_PER_EM_F64).hypot(b * UNITS_PER_EM_F64);
            let sy = (c * UNITS_PER_EM_F64).hypot(d * UNITS_PER_EM_F64);
            // A mirrored text matrix or Form `/Matrix` puts the glyph up axis on the right of
            // the baseline; synthesizing the left normal would flip every glyph box (#1774).
            let mirrored = is_mirrored_glyph_matrix(a, b, c, d, sx, sy);
            let raw_h = if sy > 1e-9 { sy } else { sx };
            if !raw_h.is_finite() || raw_h <= 1e-9 {
                continue;
            }
            let height_mm = raw_h.min(10_000.0);
            let raw_ratio = if sy > 1e-9 && sx > 1e-9 {
                sx / sy
            } else {
                1.0
            };
            let width_factor = if (raw_ratio - 1.0).abs() > 0.02 {
                raw_ratio.clamp(0.1, 10.0)
            } else {
                1.0
            };
            let (ux, uy, angle_rad) = if sx > 1e-9 {
                let ux = (a * UNITS_PER_EM_F64) / sx;
                let uy = (b * UNITS_PER_EM_F64) / sx;
                (ux, uy, uy.atan2(ux))
            } else {
                (1.0, 0.0, 0.0)
            };
            let pdf_adv_units = match &**g {
                Glyph::Outline(og) => og.advance_width(),
                Glyph::Type3(tg) => tg.advance_width(),
            };
            let adv_mm = match pdf_adv_units.filter(|w| w.is_finite() && *w > 0.0) {
                Some(w) => (w as f64) * (sx / UNITS_PER_EM_F64),
                None => {
                    estimate_glyph_advance_mm(text_str.as_deref().unwrap_or_default(), height_mm)
                        * width_factor
                }
            };
            let endpoint = origin + kurbo::Vec2::new(ux * adv_mm, uy * adv_mm);
            let (vx, vy) = glyph_up_unit(ux, uy, mirrored);
            let up = kurbo::Vec2::new(vx * height_mm, vy * height_mm);
            let glyph_bounds = Rect::from_points(origin, endpoint)
                .union(Rect::from_points(origin + up, endpoint + up));
            if !clip.overlaps(glyph_bounds)
                || region.exact().is_some_and(|r| r.rect_relation(glyph_bounds) == RectRelation::Outside)
            {
                continue;
            }
            // Count only glyphs that survive the same clip as visible text.
            let Some(text_str) = text_str else {
                self.skipped_unmapped_glyphs = self.skipped_unmapped_glyphs.saturating_add(1);
                continue;
            };
            let font_key = match &**g {
                Glyph::Outline(og) => Some(self.observe_outline_font_cap(og, &text_str)),
                Glyph::Type3(_) => None,
            };
            let seq = self.next_stream_seq;
            self.next_stream_seq = self.next_stream_seq.saturating_add(1);
            self.glyphs.push(RawGlyph {
                source: self.source.clone(),
                text: text_str,
                x_mm: origin.x,
                y_mm: origin.y,
                ux,
                uy,
                angle_rad,
                mirrored,
                height_mm,
                font_key,
                width_factor,
                adv_mm,
                layer: layer.clone(),
                rgb,
                alpha: eff_alpha,
                invisible_overlay,
                stream_seq: seq,
            });
        }
    }

    fn draw_image(&mut self, image: Image<'_, '_>, mut props: ImageDrawProps<'_>) {
        props.transform = DEVICE_TO_MM * props.transform;
        self.last_fill_glyph_run = None;
        let clip_rect = self.current_clip();
        if clip_rect.is_zero_area() {
            return;
        }
        let area = crate::pdf_guard::image_rect_intersection_area(
            props.transform,
            image.width() as f64,
            image.height() as f64,
            clip_rect,
        );
        if area <= 0.0 {
            return;
        }
        self.raster_images = self.raster_images.saturating_add(1);
        self.raster_area_mm2 = (self.raster_area_mm2 + area).min(self.page_area_mm2);
        if self.capture_images {
            let seq = self.next_stream_seq;
            self.next_stream_seq = self.next_stream_seq.saturating_add(1);
            let layer = self.current_layer();
            let remaining = self
                .image_byte_budget
                .map(|cap| cap.saturating_sub(self.image_bytes_used));
            let empty_seen = HashSet::new();
            let budget = remaining.map(|cap| {
                (cap, self.image_seen_keys.as_deref().unwrap_or(&empty_seen))
            });
            match crate::pdf_images::extract_raw_raster_image_budgeted(
                image,
                props.transform,
                Some(clip_rect),
                layer,
                budget,
            ) {
                Some((mut ri, reservation, already_seen)) => {
                    if !already_seen {
                        self.image_bytes_used = self.image_bytes_used.saturating_add(ri.rgba.len());
                    }
                    self.image_reservations.push(reservation);
                    ri.stream_seq = seq;
                    self.seen_round_dots.clear();
                    self.seen_lines.clear();
                    self.occluders.clear();
                    self.images.push(ri);
                }
                None => self.skipped_raster_images = self.skipped_raster_images.saturating_add(1),
            }
        }
    }

    fn begin_marked_content(&mut self, tag: &[u8], properties: Option<&Dict<'_>>) {
        if self.use_source_identity && self.source_error.is_none() {
            match crate::pdf_origin::decode(tag, properties) {
                Ok(Some(source)) => {
                    self.ocg_stack.push(None);
                    self.last_fill_glyph_run = None;
                    if self.source.is_some() {
                        self.source_error = Some("Nested PDF source identities");
                    } else {
                        self.source = Some(Arc::new(source));
                        self.source_depth = Some(self.ocg_stack.len());
                    }
                    return;
                }
                Err(err) => self.source_error = Some(err),
                Ok(None) => {}
            }
        }
        let mut layer_name: Option<String> = None;
        if tag == b"OC" {
            if let Some(d) = properties {
                layer_name = extract_ocg_name(d);
            }
        } else if let Some(d) = properties {
            if let Some(name) = extract_ocg_name(d) {
                layer_name = Some(name);
            }
        }
        // Fallback: if tag itself matches a property-dict OCG key.
        if layer_name.is_none() {
            if let Some(found) = self.prop_ocg_names.get(tag) {
                layer_name = Some(found.clone());
            }
        }
        self.ocg_stack.push(layer_name);
        if self.separate_dimensions && tag == DIMENSION_TAG && properties.is_none() {
            self.last_fill_glyph_run = None;
            self.dimension_depth.get_or_insert(self.ocg_stack.len());
        }
    }

    fn end_marked_content(&mut self) {
        if self.source_depth == Some(self.ocg_stack.len()) {
            self.last_fill_glyph_run = None;
            self.source = None;
            self.source_depth = None;
        }
        if self.dimension_depth == Some(self.ocg_stack.len()) {
            self.last_fill_glyph_run = None;
            self.dimension_depth = None;
        }
        self.unmatched_end |= self.ocg_stack.pop().is_none();
    }
}

fn estimate_glyph_advance_mm(text: &str, height_mm: f64) -> f64 {
    let sum_ratio: f64 = text
        .chars()
        .map(|ch| match ch {
            'W' | 'M' => 0.92,
            'w' | 'm' | '@' | '%' => 0.82,
            'I' | 'i' | 'l' | 'j' | 't' | 'f' | 'r' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' => {
                0.32
            }
            'A'..='Z' => 0.70,
            '0'..='9' => 0.58,
            ' ' => 0.30,
            c if c as u32 >= 0x2E80 => 1.00,
            _ => 0.56,
        })
        .sum();
    (height_mm * sum_ratio).max(0.05)
}

/// Suppress duplicate overprinted glyphs (e.g. faux-bold double draws shifted by a fraction
/// of glyph width, or duplicated invisible overlays matching visible glyphs) while preserving
/// real repeated characters (`"11"`, `"00"`, `"AA"`) whose baseline step is ~1× advance.
fn deduplicate_overlapping_glyphs(glyphs: &[RawGlyph]) -> Vec<RawGlyph> {
    if glyphs.len() <= 1 {
        return glyphs.to_vec();
    }
    let mut order: Vec<usize> = (0..glyphs.len()).collect();
    let source_key = |g: &RawGlyph| g.source.as_ref().map(|s| (s.kind, s.instance, s.part));
    order.sort_by(|&a, &b| {
        glyphs[a]
            .layer
            .cmp(&glyphs[b].layer)
            .then_with(|| source_key(&glyphs[a]).cmp(&source_key(&glyphs[b])))
            .then_with(|| glyphs[a].text.cmp(&glyphs[b].text))
            .then_with(|| glyphs[a].x_mm.total_cmp(&glyphs[b].x_mm))
            .then_with(|| glyphs[a].y_mm.total_cmp(&glyphs[b].y_mm))
    });
    let mut drop_flags = vec![false; glyphs.len()];
    let mut i = 0usize;
    while i < order.len() {
        let idx_i = order[i];
        if drop_flags[idx_i] {
            i += 1;
            continue;
        }
        let gi = &glyphs[idx_i];
        let tol_base = gi.adv_mm.max(gi.height_mm * 0.25);
        let mut j = i + 1;
        while j < order.len() {
            let idx_j = order[j];
            let gj = &glyphs[idx_j];
            if gj.layer != gi.layer || gj.source != gi.source || gj.text != gi.text {
                break;
            }
            let x_limit = tol_base * 1.25 * 0.35 + gi.height_mm * 1.25 * 0.25;
            if gj.x_mm - gi.x_mm > x_limit {
                break;
            }
            if gj.mirrored != gi.mirrored {
                j += 1;
                continue;
            }
            if !drop_flags[idx_j] {
                let mut da = (gj.angle_rad - gi.angle_rad).abs();
                if da > PI {
                    da = TAU - da;
                }
                let h_ratio =
                    (gj.height_mm / gi.height_mm.max(1e-9)).max(gi.height_mm / gj.height_mm.max(1e-9));
                let dx = gj.x_mm - gi.x_mm;
                let dy = gj.y_mm - gi.y_mm;
                let along = (dx * gi.ux + dy * gi.uy).abs();
                let perp = (-dx * gi.uy + dy * gi.ux).abs();
                if da <= 0.12
                    && h_ratio <= 1.25
                    && along <= tol_base * 0.35
                    && perp <= gi.height_mm * 0.25
                    && gj.alpha == gi.alpha
                {
                    drop_flags[idx_j] = true;
                }
            }
            j += 1;
        }
        i += 1;
    }
    glyphs
        .iter()
        .enumerate()
        .filter_map(|(idx, g)| (!drop_flags[idx]).then(|| g.clone()))
        .collect()
}

/// Compute `TEXT.width_factor` from the actual PDF run span divided by the renderer's natural
/// advance at `width_factor = 1.0` (single source of truth via `text_layout::line_advance_em`).
fn compute_run_width_factor(
    trimmed: &str,
    cad_height_mm: f64,
    em_per_cap: f64,
    pdf_run_width: f64,
    fallback_wf: f64,
    font: Option<&crate::lazy_font::LazyFont>,
) -> f64 {
    let em_units = crate::rich_ir::text_layout::line_advance_em(font, trimmed);
    let natural_w = cad_height_mm * em_per_cap * em_units;
    if pdf_run_width.is_finite() && pdf_run_width > 0.0 && natural_w.is_finite() && natural_w > 0.0 {
        (pdf_run_width / natural_w).clamp(0.25, 2.0)
    } else {
        fallback_wf.clamp(0.25, 2.0)
    }
}

struct TextRunAcc {
    source: Source,
    text: String,
    start_x: f64,
    start_y: f64,
    prev_x: f64,
    prev_y: f64,
    prev_adv: f64,
    ux: f64,
    uy: f64,
    angle: f64,
    mirrored: bool,
    height: f64,
    font_key: Option<u128>,
    width_factor: f64,
    layer: String,
    rgb: Option<[u8; 3]>,
    alpha: u8,
    stream_seq: usize,
}

impl TextRunAcc {
    fn start(g: &RawGlyph) -> Self {
        Self {
            source: g.source.clone(),
            text: g.text.clone(),
            start_x: g.x_mm,
            start_y: g.y_mm,
            prev_x: g.x_mm,
            prev_y: g.y_mm,
            prev_adv: g.adv_mm,
            ux: g.ux,
            uy: g.uy,
            angle: g.angle_rad,
            mirrored: g.mirrored,
            height: g.height_mm,
            font_key: g.font_key,
            width_factor: g.width_factor,
            layer: g.layer.clone(),
            rgb: g.rgb,
            alpha: g.alpha,
            stream_seq: g.stream_seq,
        }
    }

    fn flush_into(
        self,
        out: &mut Vec<RawTextEntity>,
        font_ref: Option<&crate::lazy_font::LazyFont>,
        font_cap_ratios: &HashMap<u128, f64>,
    ) {
        let trimmed = self.text.trim();
        if trimmed.is_empty() {
            return;
        }
        let end_x = self.prev_x + self.ux * self.prev_adv;
        let end_y = self.prev_y + self.uy * self.prev_adv;
        let (vx, vy) = glyph_up_unit(self.ux, self.uy, self.mirrored);
        let cx = 0.5 * (self.start_x + end_x) + vx * (0.4 * self.height);
        let cy = 0.5 * (self.start_y + end_y) + vy * (0.4 * self.height);
        let cap_scale = self
            .font_key
            .and_then(|fk| font_cap_ratios.get(&fk).copied())
            .unwrap_or(1.0 / crate::rich_ir::text_layout::EM_PER_HEIGHT);
        let em_per_cap = if cap_scale.is_finite() && cap_scale > 0.0 {
            1.0 / cap_scale
        } else {
            crate::rich_ir::text_layout::EM_PER_HEIGHT
        };
        let cad_height_mm = (self.height * cap_scale).max(1e-7);
        let pdf_run_width = (end_x - self.start_x) * self.ux + (end_y - self.start_y) * self.uy;
        let fitted_wf = compute_run_width_factor(
            trimmed,
            cad_height_mm,
            em_per_cap,
            pdf_run_width,
            self.width_factor,
            font_ref,
        );
        out.push(RawTextEntity {
            source: self.source,
            text: trimmed.to_string(),
            x_mm: self.start_x,
            y_mm: self.start_y,
            cx_mm: cx,
            cy_mm: cy,
            height_mm: cad_height_mm,
            width_factor: fitted_wf,
            angle_rad: self.angle,
            mirrored: self.mirrored,
            run_len_mm: pdf_run_width.max(0.0),
            layer: self.layer,
            rgb: self.rgb,
            alpha: self.alpha,
            stream_seq: self.stream_seq,
        });
    }
}

/// Merge sequential positioned glyphs on the same baseline/angle into clean CAD `Text` entities.
fn merge_glyphs_into_texts(
    glyphs: &[RawGlyph],
    font_cap_ratios: &HashMap<u128, f64>,
) -> Vec<RawTextEntity> {
    if glyphs.is_empty() {
        return Vec::new();
    }
    let fallback_font = crate::render::load_font(None);
    let font_ref = fallback_font.as_deref();
    let deduped = deduplicate_overlapping_glyphs(glyphs);
    let mut out: Vec<RawTextEntity> = Vec::new();
    let mut cur: Option<TextRunAcc> = None;

    for g in &deduped {
        if let Some(ref mut acc) = cur {
            let dx = g.x_mm - acc.prev_x;
            let dy = g.y_mm - acc.prev_y;
            let along = dx * acc.ux + dy * acc.uy;
            let perp = (-dx * acc.uy + dy * acc.ux).abs();
            let mut da = (g.angle_rad - acc.angle).abs();
            if da > PI {
                da = TAU - da;
            }
            let h_ratio = (g.height_mm / acc.height.max(1e-9)).max(acc.height / g.height_mm.max(1e-9));
            let gap = along - acc.prev_adv;
            let adv_ref = acc.prev_adv.max(acc.height * 0.25);
            let same_line = da <= 0.12
                && h_ratio <= 1.35
                && perp <= acc.height * 0.40
                && gap >= -adv_ref * 0.25
                && gap <= acc.height * 1.1
                && g.mirrored == acc.mirrored
                && g.layer == acc.layer
                && g.source == acc.source
                && g.rgb == acc.rgb
                && g.alpha == acc.alpha;
            if same_line {
                let is_space = g.text.chars().all(|c| c.is_whitespace());
                if !is_space
                    && gap > acc.height * 0.36
                    && !acc.text.ends_with(' ')
                    && !acc.text.is_empty()
                {
                    acc.text.push(' ');
                }
                acc.text.push_str(&g.text);
                acc.prev_x = g.x_mm;
                acc.prev_y = g.y_mm;
                acc.prev_adv = g.adv_mm;
                if acc.font_key.is_none() || !acc.font_key.is_some_and(|fk| font_cap_ratios.contains_key(&fk)) {
                    acc.font_key = g.font_key;
                }
                continue;
            }
            if let Some(finished) = cur.take() {
                finished.flush_into(&mut out, font_ref, font_cap_ratios);
            }
        }
        if !g.text.chars().all(|c| c.is_whitespace()) {
            cur = Some(TextRunAcc::start(g));
        }
    }

    if let Some(finished) = cur {
        finished.flush_into(&mut out, font_ref, font_cap_ratios);
    }
    out
}

fn mm_to_lineweight(mm: f64) -> LineWeight {
    let hundredths = (mm * 100.0).round() as i16;
    const TABLE: &[i16] = &[
        0, 5, 9, 13, 15, 18, 20, 25, 30, 35, 40, 50, 53, 60, 70, 80, 90, 100, 106, 120, 140, 158,
        200, 211,
    ];
    let best = TABLE
        .iter()
        .copied()
        .min_by_key(|v| (v - hundredths).abs())
        .unwrap_or(25);
    LineWeight::Value(best)
}

fn apply_path_style(entity: &mut EntityType, rp: &RawPathEntity) {
    let is_wide_poly = matches!(entity, EntityType::LwPolyline(lp) if lp.constant_width > 0.0);
    let is_grad_hatch = matches!(entity, EntityType::Hatch(h) if h.gradient_color.enabled);
    let c = entity.common_mut();
    c.layer = rp.layer.clone();
    if !is_grad_hatch {
        if let Some(rgb) = rp.rgb {
            if (!rp.is_fill_only || is_wide_poly) && crate::pdf_guard::is_near_black_rgb(rgb) {
                c.color = Color::from_index(7);
            } else {
                c.color = Color::from_rgb(rgb[0], rgb[1], rgb[2]);
            }
        }
    }
    if let Some(lw_mm) = rp.lineweight_mm {
        c.line_weight = mm_to_lineweight(lw_mm);
    }
    if rp.dashed {
        c.linetype = "DASHED".to_string();
    }
    if rp.alpha < 255 {
        c.transparency = acadrust::types::Transparency::Explicit(255u8.saturating_sub(rp.alpha));
    }
}

fn apply_text_style(entity: &mut EntityType, layer: &str, rgb: Option<[u8; 3]>, alpha: u8) {
    let c = entity.common_mut();
    c.layer = layer.to_string();
    if let Some(rgb) = rgb {
        if crate::pdf_guard::is_near_black_rgb(rgb) {
            c.color = Color::from_index(7);
        } else {
            c.color = Color::from_rgb(rgb[0], rgb[1], rgb[2]);
        }
    }
    if alpha < 255 {
        c.transparency = acadrust::types::Transparency::Explicit(255u8.saturating_sub(alpha));
    }
}

fn read_page_user_unit(page: &Page<'_>) -> f64 {
    let uu = page.raw().get::<f64>(b"UserUnit").unwrap_or(1.0);
    if uu.is_finite() && uu > 0.0 && uu <= 75_000.0 {
        uu
    } else {
        1.0
    }
}

fn vp_measure_unit_to_mm(raw_unit: &str) -> Option<f64> {
    let u = raw_unit.trim().trim_matches('.').to_ascii_lowercase();
    match u.as_str() {
        "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" => Some(1.0),
        "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" => Some(10.0),
        "m" | "meter" | "meters" | "metre" | "metres" => Some(1_000.0),
        "km" | "kilometer" | "kilometers" | "kilometre" | "kilometres" => Some(1_000_000.0),
        "in" | "inch" | "inches" | "\"" => Some(25.4),
        "ft" | "foot" | "feet" | "'" => Some(304.8),
        "yd" | "yard" | "yards" => Some(914.4),
        "mi" | "mile" | "miles" => Some(1_609_344.0),
        "pt" | "point" | "points" => Some(PT_TO_MM),
        _ => None,
    }
}

fn parse_nf_scale_mm(arr: &Array<'_>) -> Option<f64> {
    let nf = arr.filter_iter::<Dict<'_>>().next()?;
    let c = nf.get::<f64>(b"C").filter(|v| v.is_finite() && *v > 0.0)?;
    let unit_str = nf
        .get::<PdfString<'_>>(b"U")
        .and_then(|s| decode_pdf_text_bytes(&s))
        .or_else(|| {
            nf.get::<Name<'_>>(b"U")
                .map(|n| String::from_utf8_lossy(n.as_ref()).into_owned())
        })?;
    let unit_to_mm = vp_measure_unit_to_mm(&unit_str)?;
    let mm_per_pt = c * unit_to_mm;
    (mm_per_pt.is_finite() && mm_per_pt > 0.0).then_some(mm_per_pt)
}

fn parse_single_vp_measure(vp_dict: &Dict<'_>) -> Option<Result<(f64, f64), &'static str>> {
    let bbox_arr = vp_dict.get::<Array<'_>>(b"BBox")?;
    let coords: Vec<f64> = bbox_arr.filter_iter::<f64>().take(5).collect();
    if coords.len() != 4 || coords.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let vp_area = (coords[2] - coords[0]).abs() * (coords[3] - coords[1]).abs();
    if vp_area <= 1.0 {
        return None;
    }
    let m_dict = vp_dict.get::<Dict<'_>>(b"Measure")?;
    if let Some(st) = m_dict.get::<Name<'_>>(b"Subtype") {
        if st.as_ref() != b"RL" {
            return None;
        }
    }
    if let Some(cyx) = m_dict.get::<f64>(b"CYX") {
        if !cyx.is_finite() || (cyx - 1.0).abs() > 1e-3 {
            return Some(Err("anisotropic_vp_uncalibrated"));
        }
    }
    // ISO 32000-1/2 §12.9 Table 262: only /X and /Y convert from default user space.
    // Never fall back to /D (which is relative to /X[0], typically C = 1).
    let x_arr = m_dict.get::<Array<'_>>(b"X")?;
    let x_mm = parse_nf_scale_mm(&x_arr)?;
    if let Some(y_arr) = m_dict.get::<Array<'_>>(b"Y") {
        let Some(y_mm) = parse_nf_scale_mm(&y_arr) else {
            return Some(Err("anisotropic_vp_uncalibrated"));
        };
        if !viewport_scales_agree(x_mm, y_mm) {
            return Some(Err("anisotropic_vp_uncalibrated"));
        }
    }
    Some(Ok((vp_area, x_mm)))
}

/// Shared /VP consensus, also used to corroborate nominal printed ratios
/// against the unrounded CAD view. Never snap the geometry to the label.
pub(crate) fn viewport_scales_agree(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-3 * a.min(b).max(1e-12)
}

/// Resolve ISO 32000-1 §12.9 Page `/VP` -> `/Measure` (`/Subtype /RL`) rectilinear viewport
/// scale before falling back to title-block / graphic-scale-bar text consensus.
/// Refuses multi-scale sheets containing 2+ `/VP` entries with disagreeing scales.
fn resolve_pdf_page_vp_scale(
    page: &Page<'_>,
    user_unit: f64,
    page_dims_pt: (f64, f64),
    fallback: PdfScaleResolution,
) -> PdfScaleResolution {
    if page.raw().get::<bool>(b"MaiyulaoUncalibratedFrame") == Some(true) {
        return PdfScaleResolution {
            ratio: None,
            is_nts: fallback.is_nts,
            source: "frame_viewport_uncalibrated",
        };
    }
    let Some(vp_arr) = page.raw().get::<Array<'_>>(b"VP") else {
        return fallback;
    };
    let page_area = (page_dims_pt.0.abs() * page_dims_pt.1.abs()).max(1.0);
    let mut vps: Vec<(f64, f64)> = Vec::new();
    for vp_dict in vp_arr.filter_iter::<Dict<'_>>() {
        match parse_single_vp_measure(&vp_dict) {
            Some(Ok(pair)) => vps.push(pair),
            Some(Err(reason)) => {
                return PdfScaleResolution {
                    ratio: None,
                    is_nts: false,
                    source: reason,
                };
            }
            None => {}
        }
    }
    if vps.is_empty() {
        return fallback;
    }
    let min_s = vps.iter().map(|v| v.1).fold(f64::INFINITY, f64::min);
    let max_s = vps.iter().map(|v| v.1).fold(0.0_f64, f64::max);
    if !viewport_scales_agree(min_s, max_s) {
        return PdfScaleResolution {
            ratio: None,
            is_nts: false,
            source: "multi_viewport_uncalibrated",
        };
    }
    let max_area = vps.iter().map(|v| v.0).fold(0.0_f64, f64::max);
    if max_area < 0.25 * page_area {
        return fallback;
    }
    let ratio = vps[0].1 / (PT_TO_MM * user_unit);
    if ratio.is_finite() && (1e-4..=1e7).contains(&ratio) {
        PdfScaleResolution {
            ratio: Some(ratio),
            is_nts: false,
            source: "pdf_vp_measure",
        }
    } else {
        fallback
    }
}

/// A viewport conflict cannot be resolved by sampling dimensions from just one detail.
pub(crate) fn allows_dimension_scale(source: &str) -> bool {
    !matches!(
        source,
        "frame_viewport_uncalibrated" | "multi_viewport_uncalibrated"
            | "anisotropic_vp_uncalibrated" | "multi_scale_pdf_uncalibrated"
    )
}

/// Compact, thread-transferable decoded payload for one PDF page.
/// The per-page `InterpreterCache` and raw glyphs are dropped inside the worker thread before
/// returning this struct so peak resident memory stays bounded across large multi-page books.
struct DecodedPdfPage {
    page_idx: usize,
    paths: Vec<RawPathEntity>,
    texts: Vec<RawTextEntity>,
    images: Vec<crate::pdf_images::RawRasterImage>,
    skipped_raster_images: usize,
    short_strokes: usize,
    raster_images: usize,
    raster_area_mm2: f64,
    page_area_mm2: f64,
    unsupported_shadings: usize,
    unsupported_patterns: usize,
    skipped_unmapped_glyphs: usize,
    approximate_clips: usize,
    truncated_entities: bool,
    scale: PdfScaleResolution,
}

impl DecodedPdfPage {
    /// Fraction of the page area covered by raster imagery, in `0.0..=1.0`.
    fn raster_coverage_ratio(&self) -> f64 {
        (self.raster_area_mm2 / self.page_area_mm2.max(1.0)).clamp(0.0, 1.0)
    }

    /// Content class of the page as decoded (#919).
    fn content(&self) -> PdfPageContent {
        PdfPageContent::classify(
            self.paths.len(),
            self.texts.len(),
            self.raster_images,
            self.unsupported_shadings
                .saturating_add(self.unsupported_patterns)
                .saturating_add(self.skipped_unmapped_glyphs),
            self.truncated_entities,
        )
    }
}

/// Derive the total decoded-entity ceiling directly from repository-wide budgets
/// (`CADPEEK_MAX_EXPANDED_ENTITIES` and `CADPEEK_WORKING_SET_MB`) instead of private constants.
fn pdf_entity_budget_from_repo() -> usize {
    // Reserve at most 12.5% of the effective working-set budget for raw PDF entity ingestion
    // (~1 KiB/entity across `CadDocument` + downstream `NormalizedScene` + R-trees + multi-worker
    // transient buffers) so parallel multi-page runs never trigger swap thrashing.
    let mem_cap = (crate::memory_budget::effective_limit() / 8 / 1024).max(16_384);
    let expanded = crate::doc_loader::max_expanded_entities();
    if expanded == 0 {
        mem_cap
    } else {
        usize::try_from(expanded).unwrap_or(usize::MAX).min(mem_cap)
    }
}

/// Open a PDF via bounded length-pinned `mmap` or bounded `Read::take` fallback.
fn open_pdf_zero_copy(path: &Path) -> Result<(Pdf, Option<String>), CadError> {
    let (pdf, ver, _len) = crate::pdf_guard::open_pdf_bounded(path)?;
    Ok((pdf, ver))
}

fn strip_pdfshx2_overlay_strokes(
    paths: &mut Vec<RawPathEntity>,
    short_strokes: &mut usize,
    glyphs: &[RawGlyph],
) {
    // Each BDC owns a fresh Arc, even for repeated identical origin records.
    // The glyphs keep these allocations alive throughout this local lookup.
    let spans: HashSet<_> = glyphs.iter()
        .filter(|g| g.invisible_overlay)
        .filter_map(|g| g.source.as_ref().map(Arc::as_ptr))
        .collect();
    if spans.is_empty() {
        return;
    }
    paths.retain(|p| {
        if p.is_fill_only || !p.source.as_ref().is_some_and(|s| spans.contains(&Arc::as_ptr(s))) {
            return true;
        }
        *short_strokes = short_strokes.saturating_sub(count_glyph_sized_strokes(&p.geom));
        false
    });
}

struct PdfDecodeOpts<'a> {
    preserve_area_vertices: bool,
    page_idx: usize,
    page_entity_budget: usize,
    shared_budget: Option<&'a AtomicUsize>,
    settings: &'a InterpreterSettings,
    curve_mode: PdfCurveMode,
    materialization: PdfMaterialization,
}

impl<'a> PdfDecodeOpts<'a> {
    fn single(page_idx: usize, page_entity_budget: usize, settings: &'a InterpreterSettings) -> Self {
        Self {
            page_idx,
            page_entity_budget,
            settings,
            shared_budget: None,
            curve_mode: PdfCurveMode::Native,
            materialization: PdfMaterialization::default(),
            preserve_area_vertices: false,
        }
    }
}

/// Decode a single PDF page with a dedicated ephemeral `InterpreterCache`.
fn decode_single_pdf_page(
    pdf: &Pdf,
    page: &Page<'_>,
    opts: &PdfDecodeOpts<'_>,
) -> Result<DecodedPdfPage, CadError> {
    // Holds the decoded content's working-set charge for the whole interpretation (#1008).
    let _content_budget = crate::pdf_guard::preflight_page_content(page)?;
    let user_unit = read_page_user_unit(page);
    let pt_to_mm = PT_TO_MM * user_unit;
    let (w_pt, h_pt) = page.render_dimensions();
    let [w_mm, h_mm] = page_size_mm(page);
    let page_bbox_mm = Rect::new(0.0, 0.0, w_mm, h_mm);
    let init_aff =
        Affine::scale(pt_to_mm) * Affine::new(page.initial_transform(false).as_coeffs());

    let page_cache = InterpreterCache::new();
    let device = DEVICE_TO_MM.inverse();
    let mut context = Context::new(
        device * init_aff,
        device.transform_rect_bbox(page_bbox_mm),
        &page_cache,
        pdf.xref(),
        opts.settings.clone(),
    );
    let mut collector = PdfVectorCollector::new(
        page_bbox_mm,
        page,
        opts.page_entity_budget,
        opts.shared_budget,
    );
    collector.curve_mode = opts.curve_mode;
    collector.capture_images = opts.materialization.capture_images;
    collector.image_byte_budget = opts.materialization.image_byte_budget;
    collector.image_seen_keys = opts.materialization.image_seen_keys.clone();
    collector.separate_dimensions = opts.materialization.separate_dimensions;
    collector.use_source_identity = opts.materialization.use_source_identity;
    collector.preserve_area_vertices = opts.preserve_area_vertices;
    collector.preserve_coincident_lines = opts.materialization.preserve_coincident_lines;
    interpret_page(page, &mut context, &mut collector);
    if let Some(err) = collector.source_error {
        return Err(CadError::invalid_args(err));
    }
    if collector.use_source_identity && (!collector.ocg_stack.is_empty() || collector.unmatched_end) {
        return Err(CadError::invalid_args("Unbalanced PDF marked content in source identity mode"));
    }
    if collector.separate_dimensions && (!collector.ocg_stack.is_empty() || collector.unmatched_end) {
        return Err(CadError::invalid_args("Unbalanced PDF marked content in dimension separation mode".to_owned()));
    }

    strip_pdfshx2_overlay_strokes(
        &mut collector.paths,
        &mut collector.short_strokes,
        &collector.glyphs,
    );
    let texts = merge_glyphs_into_texts(&collector.glyphs, &collector.font_cap_ratios);
    let scale_inputs: Vec<PdfScaleText<'_>> = texts
        .iter()
        .map(|t| PdfScaleText {
            text: t.text.as_str(),
            cx_mm: t.cx_mm,
            cy_mm: t.cy_mm,
            height_mm: t.height_mm,
        })
        .collect();
    // The page size picks among sheet-bound alternatives (`SCALE 1:100 @ A1 / 1:200 @ A3`).
    let text_scale = resolve_pdf_paper_scale_on_sheet(&scale_inputs, Some((w_mm, h_mm)));
    let scale = resolve_pdf_page_vp_scale(page, user_unit, (w_pt as f64, h_pt as f64), text_scale);

    Ok(DecodedPdfPage {
        page_idx: opts.page_idx,
        paths: collector.paths,
        texts,
        images: collector.images,
        skipped_raster_images: collector.skipped_raster_images,
        short_strokes: collector.short_strokes,
        raster_images: collector.raster_images,
        raster_area_mm2: collector.raster_area_mm2,
        page_area_mm2: collector.page_area_mm2,
        unsupported_shadings: collector.unsupported_shadings,
        unsupported_patterns: collector.unsupported_patterns,
        skipped_unmapped_glyphs: collector.skipped_unmapped_glyphs,
        approximate_clips: collector.approximate_clips,
        truncated_entities: collector.truncated_entities,
        scale,
    })
}

/// Dimensionless stroked-text detector: flags vector blueprints whose readable text density per
/// glyph-sized paper stroke (`0.05..=8.0 mm`) falls far below normal CAD-exported PDFs, catching
/// both pure zero-text sheets and hybrid sheets whose title block has a few real strings (including
/// scale notes) while drawing annotations were outlined as strokes.
fn is_stroked_text_suspected(
    is_raster_only: bool,
    text_entities: usize,
    short_strokes: usize,
) -> bool {
    if is_raster_only {
        return false;
    }
    if text_entities == 0 && short_strokes >= 200 {
        return true;
    }
    if short_strokes >= 1_000 {
        let ratio = (text_entities as f64) / (short_strokes as f64);
        return ratio < STROKED_TEXT_MAX_RATIO;
    }
    false
}

fn build_cad_entity_from_raw(geom: RawGeom, coord_scale: f64) -> EntityType {
    match geom {
        RawGeom::Line { p0, p1 } => EntityType::Line(CadLine::from_points(
            Vector3::new(p0[0] * coord_scale, p0[1] * coord_scale, 0.0),
            Vector3::new(p1[0] * coord_scale, p1[1] * coord_scale, 0.0),
        )),
        RawGeom::Polyline { pts, closed } => {
            let mut poly = LwPolyline::from_points(
                pts.into_iter()
                    .map(|pt| Vector2::new(pt[0] * coord_scale, pt[1] * coord_scale))
                    .collect(),
            );
            poly.is_closed = closed;
            EntityType::LwPolyline(poly)
        }
        RawGeom::BulgePolyline { pts, bulges, closed } => {
            let mut poly = LwPolyline::new();
            for (pt, b) in pts.into_iter().zip(bulges) {
                poly.add_point_with_bulge(Vector2::new(pt[0] * coord_scale, pt[1] * coord_scale), b);
            }
            poly.is_closed = closed;
            EntityType::LwPolyline(poly)
        }
        RawGeom::Circle { center, radius } => EntityType::Circle(CadCircle::from_center_radius(
            Vector3::new(center[0] * coord_scale, center[1] * coord_scale, 0.0),
            radius * coord_scale,
        )),
        RawGeom::Arc { center, radius, start_rad, end_rad } => {
            EntityType::Arc(CadArc::from_center_radius_angles(
                Vector3::new(center[0] * coord_scale, center[1] * coord_scale, 0.0),
                radius * coord_scale,
                start_rad,
                end_rad,
            ))
        }
        RawGeom::Ellipse { center, major_axis, ratio, start_param, end_param } => {
            let mut el = CadEllipse::from_center_axes(
                Vector3::new(center[0] * coord_scale, center[1] * coord_scale, 0.0),
                Vector3::new(major_axis[0] * coord_scale, major_axis[1] * coord_scale, 0.0),
                ratio,
            );
            el.start_parameter = start_param;
            el.end_parameter = end_param;
            EntityType::Ellipse(Box::new(el))
        }
        RawGeom::Spline { control_points, knots, closed } => {
            let mut sp = CadSpline::new();
            sp.degree = 3;
            sp.flags.planar = true;
            sp.flags.closed = closed;
            sp.control_points = control_points
                .into_iter()
                .map(|p| Vector3::new(p[0] * coord_scale, p[1] * coord_scale, 0.0))
                .collect();
            sp.knots = knots;
            EntityType::Spline(Box::new(sp))
        }
        RawGeom::SolidHatch { loops } => {
            if let Some((pts, closed, cw_world)) =
                crate::pdf_patterns::try_recover_wide_ribbon_polyline(&loops, coord_scale)
            {
                let mut poly = LwPolyline::from_points(
                    pts.into_iter()
                        .map(|pt| Vector2::new(pt[0] * coord_scale, pt[1] * coord_scale))
                        .collect(),
                );
                poly.is_closed = closed;
                poly.constant_width = cw_world;
                return EntityType::LwPolyline(poly);
            }
            let mut hatch = CadHatch::solid();
            hatch.style = HatchStyleType::Normal;
            let external_flags = classify_loop_external_flags(&loops);
            for (lp, is_ext) in loops.into_iter().zip(external_flags) {
                let mut flags = BoundaryPathFlags::POLYLINE;
                flags.set_external(is_ext);
                let mut bp = BoundaryPath::with_flags(flags);
                let verts: Vec<Vector3> = lp
                    .into_iter()
                    .map(|p| Vector3::new(p[0] * coord_scale, p[1] * coord_scale, 0.0))
                    .collect();
                bp.add_edge(BoundaryEdge::Polyline(PolylineEdge {
                    vertices: verts,
                    is_closed: true,
                }));
                hatch.add_path(bp);
            }
            EntityType::Hatch(Box::new(hatch))
        }
        RawGeom::GradientHatch { loops, spec } => EntityType::Hatch(Box::new(
            crate::pdf_patterns::build_gradient_hatch(loops, &spec, coord_scale),
        )),
        RawGeom::PatternHatch { loops, lines } => EntityType::Hatch(Box::new(
            crate::pdf_patterns::build_pattern_hatch(loops, &lines, coord_scale),
        )),
        RawGeom::RoundDot { center, diameter } => {
            let r_mid = (diameter * 0.25) * coord_scale;
            let w = (diameter * 0.5) * coord_scale;
            let cx = center[0] * coord_scale;
            let cy = center[1] * coord_scale;
            let mut poly = LwPolyline::new();
            poly.add_point_with_bulge(Vector2::new(cx - r_mid, cy), 1.0);
            poly.add_point_with_bulge(Vector2::new(cx + r_mid, cy), 1.0);
            poly.is_closed = true;
            poly.constant_width = w;
            EntityType::LwPolyline(poly)
        }
    }
}

struct MaterializedPage {
    entity_stream_order: Vec<(acadrust::Handle, usize)>,
    source_entities: usize,
}

fn append_decoded_page_to_doc(
    doc: &mut CadDocument,
    known_layers: &mut HashSet<String>,
    has_dashed: &mut bool,
    decoded: DecodedPdfPage,
    coord_scale_override: Option<f64>,
) -> MaterializedPage {
    let force_model = coord_scale_override.is_some();
    // Geometry and text arrive in paper mm on every page; `coord_scale` converts calibrated pages
    // into model mm (`1.0` leaves uncalibrated/NTS pages in paper mm). Physical sheet dimensions
    // stay unscaled in `layout.paper_width`/`paper_height` (`plot_paper_units = 1` = mm);
    // calibration and NTS status live on `probe.pdf_scale_ratio` and `degraded_reasons`.
    let coord_scale = coord_scale_override.or(decoded.scale.ratio).unwrap_or(1.0);
    let layout_name = if force_model || decoded.page_idx == 0 {
        None
    } else {
        Some(format!("Page {}", decoded.page_idx + 1))
    };

    let mut order = Vec::with_capacity(decoded.paths.len() + decoded.texts.len());
    let mut source_entities = 0;
    let mut add_ent = |doc: &mut CadDocument, mut ent: EntityType, seq: usize, source: Source| {
        if let Some(origin) = source.as_deref() {
            cad_kernel::origin::attach(ent.common_mut(), *origin);
        }
        let res = if let Some(ref lname) = layout_name {
            doc.add_entity_to_layout(ent, lname)
        } else {
            doc.add_entity(ent)
        };
        match res {
            Ok(h) => {
                order.push((h, seq));
                source_entities += usize::from(source.is_some());
            }
            Err(err) => {
                crate::cad_trace!("pdf_ingest.add_entity_failed", "error" => format!("{err}"));
            }
        }
    };

    for rp in decoded.paths {
        if known_layers.insert(rp.layer.clone()) {
            if let Err(err) = doc.layers.add(Layer::new(rp.layer.clone())) {
                crate::cad_trace!("pdf_ingest.add_layer_failed", "layer" => &rp.layer, "error" => format!("{err}"));
            }
        }
        if rp.dashed {
            *has_dashed = true;
        }
        let seq = rp.stream_seq;
        let mut ent = build_cad_entity_from_raw(rp.geom.clone(), coord_scale);
        apply_path_style(&mut ent, &rp);
        add_ent(doc, ent, seq, rp.source);
    }

    for rt in decoded.texts {
        if known_layers.insert(rt.layer.clone()) {
            if let Err(err) = doc.layers.add(Layer::new(rt.layer.clone())) {
                crate::cad_trace!("pdf_ingest.add_layer_failed", "layer" => &rt.layer, "error" => format!("{err}"));
            }
        }
        let h = (rt.height_mm * coord_scale).max(1e-7);
        let seq = rt.stream_seq;
        let (rotation, mirror_flags) = mirrored_text_pose(rt.angle_rad, rt.mirrored);
        let ink_center = mirrored_text_ink_center(&rt);
        let mut t = CadText::with_value(
            rt.text,
            Vector3::new(rt.x_mm * coord_scale, rt.y_mm * coord_scale, 0.0),
        )
        .with_height(h)
        .with_rotation(rotation.rem_euclid(TAU));
        t.width_factor = rt.width_factor;
        t.generation_flags |= mirror_flags;
        if let Some([ax, ay]) = ink_center {
            // Justify mirrored TEXT at the middle of its true ink: a mirror about that point
            // keeps the box in place, so readers that draw or bound TEXT without group 71
            // (render, bbox, labels, inspect, query) still land on the PDF's ink (#1774).
            t.horizontal_alignment = TextHorizontalAlignment::Middle;
            t.vertical_alignment = TextVerticalAlignment::Baseline;
            t.alignment_point = Some(Vector3::new(ax * coord_scale, ay * coord_scale, 0.0));
        }
        let mut ent = EntityType::Text(Box::new(t));
        apply_text_style(&mut ent, &rt.layer, rt.rgb, rt.alpha);
        add_ent(doc, ent, seq, rt.source);
    }
    MaterializedPage { entity_stream_order: order, source_entities }
}

struct PdfParallelFoldResult {
    total_vectors: usize,
    total_texts: usize,
    total_short_strokes: usize,
    total_rasters: usize,
    max_raster_coverage_ratio: f64,
    truncated_pages: bool,
    truncated_entities: bool,
    primary_scale: PdfScaleResolution,
    layout_scales: Vec<PdfScaleResolution>,
}

fn decode_all_pdf_pages_parallel(
    pdf: &Pdf,
    pages: &[Page<'_>],
    entity_budget: usize,
    settings: &InterpreterSettings,
    doc: &mut CadDocument,
    known_layers: &mut HashSet<String>,
    layer_names: &mut PdfLayerNames,
    has_dashed: &mut bool,
) -> Result<PdfParallelFoldResult, CadError> {
    let total_pages = pages.len();
    let batch_size = cad_runtime::compute_pool::compute_pool_threads()
        .unwrap_or_else(rayon::current_num_threads)
        .clamp(2, 8);
    let shared_budget = AtomicUsize::new(entity_budget);
    let mut out = PdfParallelFoldResult {
        total_vectors: 0,
        total_texts: 0,
        total_short_strokes: 0,
        total_rasters: 0,
        max_raster_coverage_ratio: 0.0,
        truncated_pages: false,
        truncated_entities: false,
        layout_scales: Vec::new(),
        primary_scale: PdfScaleResolution {
            ratio: None,
            is_nts: false,
            source: "uncalibrated",
        },
    };
    let mut page_start = 0usize;
    while page_start < total_pages {
        crate::cache_version::check_cancelled_typed()?;
        if shared_budget.load(Ordering::Relaxed) == 0 {
            out.truncated_pages = true;
            out.truncated_entities = true;
            break;
        }
        let page_end = (page_start + batch_size).min(total_pages);
        let batch_decoded: Vec<Result<DecodedPdfPage, CadError>> =
            cad_runtime::compute_pool::run_in_compute_pool(|| {
                (page_start..page_end)
                    .into_par_iter()
                    .map(|idx| {
                        decode_single_pdf_page(
                            pdf,
                            &pages[idx],
                            &PdfDecodeOpts {
                                preserve_area_vertices: false,
                                page_idx: idx,
                                page_entity_budget: entity_budget,
                                shared_budget: Some(&shared_budget),
                                settings,
                                curve_mode: PdfCurveMode::Native,
                                materialization: PdfMaterialization::default(),
                            },
                        )
                    })
                    .collect()
            });

        for decoded_res in batch_decoded {
            let mut decoded = decoded_res?;
            if decoded.page_idx == 0 {
                out.primary_scale = decoded.scale.clone();
            } else {
                // Batches are folded in page order. Keep metadata, never the decoded paths.
                out.layout_scales.push(decoded.scale.clone());
            }
            let ratio = decoded.raster_coverage_ratio();
            out.max_raster_coverage_ratio = out.max_raster_coverage_ratio.max(ratio);
            out.total_vectors = out.total_vectors.saturating_add(decoded.paths.len());
            out.total_texts = out.total_texts.saturating_add(decoded.texts.len());
            out.total_short_strokes =
                out.total_short_strokes.saturating_add(decoded.short_strokes);
            out.total_rasters = out.total_rasters.saturating_add(decoded.raster_images);
            out.truncated_entities |= decoded.truncated_entities;
            resolve_layer_names(&mut decoded, layer_names);
            append_decoded_page_to_doc(doc, known_layers, has_dashed, decoded, None);
        }
        page_start = page_end;
    }
    if shared_budget.load(Ordering::Relaxed) == 0 && page_start < total_pages {
        out.truncated_pages = true;
        out.truncated_entities = true;
    }
    Ok(out)
}

struct SinglePageFoldOut<'a> {
    doc: &'a mut CadDocument,
    known_layers: &'a mut HashSet<String>,
    layer_names: &'a mut PdfLayerNames,
    has_dashed: &'a mut bool,
}

/// Decode a single PDF page cleanly when callers only need `SinglePage` scope.
fn decode_single_pdf_page_fold(
    pdf: &Pdf,
    pages: &[Page<'_>],
    target_idx: usize,
    entity_budget: usize,
    settings: &InterpreterSettings,
    out: &mut SinglePageFoldOut<'_>,
) -> Result<PdfParallelFoldResult, CadError> {
    let mut single = PdfParallelFoldResult {
        total_vectors: 0,
        total_texts: 0,
        total_short_strokes: 0,
        total_rasters: 0,
        max_raster_coverage_ratio: 0.0,
        truncated_pages: false,
        truncated_entities: false,
        layout_scales: Vec::new(),
        primary_scale: PdfScaleResolution {
            ratio: None,
            is_nts: false,
            source: "uncalibrated",
        },
    };
    if let Some(page) = pages.get(target_idx) {
        crate::cache_version::check_cancelled_typed()?;
        let mut decoded = decode_single_pdf_page(
            pdf,
            page,
            &PdfDecodeOpts {
                preserve_area_vertices: false,
                page_idx: target_idx,
                page_entity_budget: entity_budget,
                shared_budget: None,
                settings,
                curve_mode: PdfCurveMode::Native,
                materialization: PdfMaterialization::default(),
            },
        )?;
        single.max_raster_coverage_ratio = decoded.raster_coverage_ratio();
        single.total_vectors = decoded.paths.len();
        single.total_texts = decoded.texts.len();
        single.total_short_strokes = decoded.short_strokes;
        single.total_rasters = decoded.raster_images;
        single.truncated_entities = decoded.truncated_entities;
        single.primary_scale = decoded.scale.clone();
        resolve_layer_names(&mut decoded, out.layer_names);
        append_decoded_page_to_doc(
            out.doc,
            out.known_layers,
            out.has_dashed,
            decoded,
            None,
        );
    }
    Ok(single)
}

/// Index the unscaled physical sheet (mm, `plot_paper_units = 1`) without decoding its contents
/// or applying the drawing scale. Page geometry is scaled into model mm separately when calibrated.
fn add_pdf_layout(doc: &mut CadDocument, page: &Page<'_>, number: usize) -> Result<(), CadError> {
    let name = format!("Page {number}");
    let handle = doc.add_layout(&name).map_err(|err| CadError::parse_error(err.to_string()))?;
    let Some(acadrust::objects::ObjectType::Layout(layout)) = doc.objects.get_mut(&handle) else {
        return Err(CadError::parse_error(format!("Missing PDF layout {name}")));
    };
    let (width, height) = page.render_dimensions();
    let mm_per_point = PT_TO_MM * read_page_user_unit(page);
    layout.plot_paper_units = 1;
    layout.paper_width = width as f64 * mm_per_point;
    layout.paper_height = height as f64 * mm_per_point;
    Ok(())
}

/// Load a vector PDF file via `hayro-interpret` with full page-directory indexing and either
/// on-demand single-page decoding (`SinglePage`) or streaming `rayon` parallel batches (`AllPages`).
pub(crate) fn load_pdf_as_cad_document_scoped(
    path: &Path,
    scope: PdfLoadScope,
) -> Result<PdfIngestOutcome, CadError> {
    let (pdf, pdf_version) = open_pdf_zero_copy(path)?;
    let pages = pdf.pages();
    let total_pages = pages.len();
    if total_pages == 0 {
        return Err(CadError::empty_drawing(path.display().to_string()));
    }

    let entity_budget = pdf_entity_budget_from_repo();
    let settings = InterpreterSettings::default();

    let mut doc = CadDocument::new();
    doc.header.measurement = 1;
    // PDFs carry embedded/standard PDF fonts rather than AutoCAD SHX files; clear the
    // default `txt` SHX filename on `Standard` so PDFs do not emit bogus `missing_shx_fonts`.
    if let Some(std_style) = doc.text_styles.get_mut("Standard") {
        std_style.font_file.clear();
        std_style.big_font_file.clear();
    }
    // Index the complete page directory (`Model` + `Page 2` .. `Page N`) upfront with zero
    // arbitrary 100-page truncation so callers can inspect the full catalog and jump directly to
    // any page via `--layout "Page N"`.
    for (page_idx, page) in pages.iter().enumerate().skip(1) {
        add_pdf_layout(&mut doc, page, page_idx + 1)?;
    }

    let mut has_dashed = false;
    let mut known_layers: HashSet<String> = HashSet::new();
    known_layers.insert("0".to_string());
    let mut layer_names = PdfLayerNames::default();

    let fold = match scope {
        PdfLoadScope::SinglePage(target_idx) => decode_single_pdf_page_fold(
            &pdf,
            pages,
            target_idx,
            entity_budget,
            &settings,
            &mut SinglePageFoldOut {
                doc: &mut doc,
                known_layers: &mut known_layers,
                layer_names: &mut layer_names,
                has_dashed: &mut has_dashed,
            },
        )?,
        PdfLoadScope::AllPages => decode_all_pdf_pages_parallel(
            &pdf,
            pages,
            entity_budget,
            &settings,
            &mut doc,
            &mut known_layers,
            &mut layer_names,
            &mut has_dashed,
        )?,
    };

    if has_dashed && !doc.line_types.contains("DASHED") {
        if let Err(err) = doc.line_types.add(LineType::dashed()) {
            crate::cad_trace!("pdf_ingest.add_linetype_failed", "error" => format!("{err}"));
        }
    }

    // Read-only ingestion does not count unsupported paints across pages; only the raster-only
    // verdict is consumed here, and it does not depend on that counter.
    let is_raster_only = PdfPageContent::classify(
        fold.total_vectors,
        fold.total_texts,
        fold.total_rasters,
        0,
        fold.truncated_entities,
    )
    .is_raster_only();
    let has_raster_underlay = fold.max_raster_coverage_ratio >= HYBRID_RASTER_COVERAGE_THRESHOLD;
    let stroked_text_suspected = is_stroked_text_suspected(
        is_raster_only,
        fold.total_texts,
        fold.total_short_strokes,
    );
    let mut primary_scale = fold.primary_scale;
    let mut layout_scales = fold.layout_scales;
    if !is_raster_only {
        calibrate_pdf_sheets_by_dimensions(&mut doc, scope, &mut primary_scale, &mut layout_scales);
    }
    // Set `$INSUNITS = 4` (Millimeters) ONLY when scale calibration succeeded on vector content.
    // Uncalibrated, NTS, or raster-only PDFs stay `$INSUNITS = 0` (Unitless) so takeoff fails closed.
    doc.header.insertion_units = if !is_raster_only && primary_scale.ratio.is_some() {
        4 // Millimeters
    } else {
        0 // Unitless
    };
    if let Some(ratio) = primary_scale.ratio.filter(|_| doc.header.insertion_units != 0) {
        write_pdf_scale_provenance_xrecord(&mut doc, ratio, primary_scale.source);
    }

    Ok(PdfIngestOutcome {
        doc,
        pdf_version,
        page_count: total_pages,
        vector_entities: fold.total_vectors,
        text_entities: fold.total_texts,
        raster_images: fold.total_rasters,
        raster_coverage_ratio: fold.max_raster_coverage_ratio,
        has_raster_underlay,
        is_raster_only,
        stroked_text_suspected,
        layout_scales: layout_scales.into(),
        scale_ratio: primary_scale.ratio,
        scale_source: primary_scale.source,
        is_nts: primary_scale.is_nts,
        truncated_pages: fold.truncated_pages,
        truncated_entities: fold.truncated_entities,
    })
}

/// Default SHX font restored on `Standard` when a PDF-derived document is materialized to
/// DWG/DXF (matches `drawing::settings::apply_default_standard_text_style`).
#[cfg(test)]
pub(crate) const PDF_EXPORT_STANDARD_FONT: &str =
    crate::drawing::settings::DEFAULT_STANDARD_FONT_FILE;
/// Default SHX BigFont (CJK) restored on `Standard` alongside [`PDF_EXPORT_STANDARD_FONT`].
#[cfg(test)]
pub(crate) const PDF_EXPORT_STANDARD_BIGFONT: &str =
    crate::drawing::settings::DEFAULT_STANDARD_BIGFONT_FILE;

/// Restore the default `Standard` SHX + BigFont before a PDF-derived document is written to
/// DWG/DXF (issue #850).
///
/// PDF ingest clears `Standard.font_file` / `big_font_file` so read-only inspection does not
/// report bogus `missing_shx_fonts`. A materialized CAD file with an empty `Standard` font,
/// however, renders CJK annotations as `???` in AutoCAD/BricsCAD. Delegates to
/// `drawing::settings::restore_default_standard_text_style_if_empty` so explicit primary,
/// TrueType, or BigFont settings are preserved while missing SHX+BigFont defaults are filled.
#[cfg_attr(not(feature = "agent-compiler"), allow(dead_code))]
pub(crate) fn restore_pdf_export_standard_fonts(doc: &mut CadDocument) {
    crate::drawing::settings::restore_default_standard_text_style_if_empty(doc);
}

/// Decode one target PDF page (`1`-based) directly into `*Model_Space` of a fresh `AC1027`
/// `CadDocument` with explicit scale handling for `cad.importPdf`.
#[cfg(test)]
pub(crate) fn load_single_pdf_page_for_export(
    path: &Path,
    page_1based: usize,
    scale_mode: PdfScaleMode,
    curve_mode: PdfCurveMode,
) -> Result<PdfExportOutcome, CadError> {
    load_single_pdf_page_for_export_with_mode(path, page_1based, scale_mode, curve_mode, PdfMaterialization::default())
}

/// Keep the graphics editable, using the existing non-plot policy for
/// default length, area and audit queries. Never reuse a source layer.
fn isolate_dimension_layer(page: &mut DecodedPdfPage) -> Result<Option<String>, CadError> {
    let layers = page.paths.iter().map(|p| &p.layer)
        .chain(page.texts.iter().map(|t| &t.layer))
        .chain(page.images.iter().map(|i| &i.layer));
    let mut marked = false;
    let names: HashSet<_> = layers.map(|s| {
        marked |= s.starts_with(DIMENSION_PREFIX);
        s.trim_start_matches(DIMENSION_PREFIX).to_ascii_lowercase()
    }).collect();
    if !marked {
        return Ok(None);
    }
    let name = (0..=names.len())
        .map(|i| format!("PDF-DIM-{i}"))
        .find(|s| !names.contains(&s.to_ascii_lowercase()))
        .ok_or_else(|| CadError::invalid_args("Cannot allocate a PDF dimension layer".to_owned()))?;
    for layer in page.paths.iter_mut().map(|p| &mut p.layer)
        .chain(page.texts.iter_mut().map(|t| &mut t.layer))
        .chain(page.images.iter_mut().map(|i| &mut i.layer))
    {
        if layer.starts_with(DIMENSION_PREFIX) {
            layer.clone_from(&name);
        }
    }
    Ok(Some(name))
}

fn register_origins(doc: &mut CadDocument, page: &DecodedPdfPage) -> Result<(), CadError> {
    let mut kinds = HashMap::new();
    let sources = page.paths.iter().filter_map(|p| p.source.as_deref())
        .chain(page.texts.iter().filter_map(|t| t.source.as_deref()));
    for origin in sources {
        if kinds.insert(origin.instance, origin.kind).is_some_and(|kind| kind != origin.kind) {
            return Err(CadError::invalid_args("Conflicting PDF origin types for one instance"));
        }
    }
    if !kinds.is_empty() {
        cad_kernel::origin::register(doc).map_err(|e| CadError::invalid_args(e.to_string()))?;
    }
    Ok(())
}

/// Width and height of a page as it is shown, with its rotation applied.
fn page_size_mm(page: &Page<'_>) -> [f64; 2] {
    let pt_to_mm = PT_TO_MM * read_page_user_unit(page);
    let (w_pt, h_pt) = page.render_dimensions();
    [f64::from(w_pt) * pt_to_mm, f64::from(h_pt) * pt_to_mm]
}

/// [`page_size_mm`] of one page of a file, without reading what is drawn on it.
pub(crate) fn read_page_size_mm(path: &Path, page_1based: usize) -> Result<[f64; 2], CadError> {
    let (pdf, _, _, _reading) = crate::pdf_guard::open_pdf_bounded_budgeted(path)?;
    let pages = pdf.pages();
    let index = checked_page_index(path, page_1based, pages.len())?;
    Ok(page_size_mm(&pages[index]))
}

fn checked_page_index(path: &Path, page_1based: usize, total_pages: usize) -> Result<usize, CadError> {
    if total_pages == 0 {
        return Err(CadError::empty_drawing(path.display().to_string()));
    }
    page_1based
        .checked_sub(1)
        .filter(|&idx| idx < total_pages)
        .ok_or_else(|| {
            CadError::invalid_args(format!(
                "PDF page {page_1based} out of range (1..={total_pages})"
            ))
        })
}

/// Variant of [`load_single_pdf_page_for_export`] that also optionally captures decoded raster
/// images so the caller can run VLM handoff checks before writing any sidecar PNG files to disk.
pub(crate) fn load_single_pdf_page_for_export_with_mode(
    path: &Path,
    page_1based: usize,
    scale_mode: PdfScaleMode,
    curve_mode: PdfCurveMode,
    materialization: PdfMaterialization,
) -> Result<PdfExportOutcome, CadError> {
    let (pdf, _ver, _len, _reading) = crate::pdf_guard::open_pdf_bounded_budgeted(path)?;
    let pages = pdf.pages();
    let total_pages = pages.len();
    let page_idx = checked_page_index(path, page_1based, total_pages)?;
    let page_size = page_size_mm(&pages[page_idx]);
    let entity_budget = pdf_entity_budget_from_repo();
    let settings = InterpreterSettings::default();
    crate::cache_version::check_cancelled_typed()?;
    let separate_dimensions = materialization.separate_dimensions;
    let use_source_identity = materialization.use_source_identity;
    let recover_placements = use_source_identity && materialization.recover_placements;
    let area_data = if use_source_identity && scale_mode == PdfScaleMode::Auto {
        crate::pdf_origin::read_area_data(&pages[page_idx])?
    } else {
        None
    };
    let options = PdfDecodeOpts {
        preserve_area_vertices: area_data.is_some(),
        curve_mode,
        materialization,
        ..PdfDecodeOpts::single(page_idx, entity_budget, &settings)
    };
    let mut decoded = decode_single_pdf_page(&pdf, &pages[page_idx], &options)?;
    resolve_layer_names(&mut decoded, &mut PdfLayerNames::default());

    let placement_paths = if recover_placements {
        let paths = crate::pdf_origin::read_placements(&pages[page_idx], entity_budget)?;
        if !paths.is_empty() && decoded.truncated_entities {
            return Err(CadError::invalid_args("Cannot recover placements from truncated PDF geometry"));
        }
        paths
    } else {
        HashMap::new()
    };
    let raster_coverage_ratio = decoded.raster_coverage_ratio();
    let page_content = decoded.content();
    let vector_entities = decoded.paths.len();
    let text_entities = decoded.texts.len();
    let raster_images = decoded.raster_images;
    let dimension_layer = separate_dimensions.then(|| isolate_dimension_layer(&mut decoded)).transpose()?.flatten();
    let images = std::mem::take(&mut decoded.images);
    let skipped_raster_images = decoded.skipped_raster_images;
    let unsupported_shadings = decoded.unsupported_shadings;
    let unsupported_patterns = decoded.unsupported_patterns;
    let skipped_unmapped_glyphs = decoded.skipped_unmapped_glyphs;
    let approximate_clips = decoded.approximate_clips;
    let truncated_entities = decoded.truncated_entities;
    let is_nts = decoded.scale.is_nts;
    let (mut scale_ratio, mut scale_source, mut coord_scale, mut insunits) = match scale_mode {
        PdfScaleMode::Paper => (None, "paper_mm", 1.0, 0_i16),
        PdfScaleMode::Fixed(s) => (Some(s), "explicit", s, 4_i16),
        PdfScaleMode::Auto => match decoded.scale.ratio {
            Some(r) => (Some(r), decoded.scale.source, r, 4_i16),
            None => (None, decoded.scale.source, 1.0, 0_i16),
        },
    };
    let is_raster_only = page_content.is_raster_only();
    let has_raster_underlay = raster_coverage_ratio >= HYBRID_RASTER_COVERAGE_THRESHOLD;
    let stroked_text_suspected =
        is_stroked_text_suspected(is_raster_only, text_entities, decoded.short_strokes);

    let mut doc = CadDocument::new();
    doc.version = acadrust::DxfVersion::AC1027;
    doc.header.measurement = 1;
    // Retain AutoCAD-compatible SHX + BigFont defaults on Standard when exporting PDF
    // pages to DWG/DXF so CJK text does not render as missing-glyph `?` placeholders.
    crate::drawing::settings::apply_default_standard_text_style(&mut doc);
    let mut known_layers = HashSet::new();
    known_layers.insert("0".to_string());
    let mut has_dashed = false;
    if let Some(name) = &dimension_layer {
        let mut layer = Layer::new(name.clone());
        layer.is_plottable = false;
        doc.layers.add(layer).map_err(|e| CadError::invalid_args(e.to_string()))?;
        known_layers.insert(name.clone());
    }
    if use_source_identity {
        register_origins(&mut doc, &decoded)?;
    }
    let MaterializedPage { entity_stream_order, source_entities } = append_decoded_page_to_doc(
        &mut doc,
        &mut known_layers,
        &mut has_dashed,
        decoded,
        Some(coord_scale),
    );
    if use_source_identity && entity_stream_order.len() != vector_entities + text_entities {
        return Err(CadError::invalid_args("PDF materialization lost vector or text entities"));
    }
    if scale_mode == PdfScaleMode::Auto && scale_ratio.is_none() && !is_nts && !is_raster_only
        && allows_dimension_scale(scale_source)
    {
        apply_dimension_consensus_scale(&mut doc, &mut scale_ratio, &mut scale_source, &mut coord_scale, &mut insunits);
    }
    if has_dashed && !doc.line_types.contains("DASHED") {
        if let Err(err) = doc.line_types.add(LineType::dashed()) {
            crate::cad_trace!("pdf_ingest.add_linetype_failed", "error" => format!("{err}"));
        }
    }
    doc.header.insertion_units = if is_raster_only { 0 } else { insunits };
    if let Some(ratio) = scale_ratio.filter(|_| doc.header.insertion_units != 0) {
        write_pdf_scale_provenance_xrecord(&mut doc, ratio, scale_source);
    }

    Ok(PdfExportOutcome {
        area_data,
        doc,
        placement_paths,
        page_1based,
        page_count: total_pages,
        page_size_mm: page_size,
        vector_entities,
        text_entities,
        raster_images,
        raster_coverage_ratio,
        has_raster_underlay,
        page_content,
        stroked_text_suspected,
        unsupported_shadings,
        unsupported_patterns,
        skipped_unmapped_glyphs,
        approximate_clips,
        scale_ratio,
        scale_source,
        is_nts,
        truncated_entities,
        coord_scale,
        images,
        skipped_raster_images,
        dimension_layer,
        entity_stream_order,
        source_entities,
    })
}

fn apply_dimension_consensus_scale(
    doc: &mut CadDocument,
    scale_ratio: &mut Option<f64>,
    scale_source: &mut &'static str,
    coord_scale: &mut f64,
    insunits: &mut i16,
) {
    let probe = crate::cad_recover::dimensions::probe_dimension_consensus_scale(doc);
    if let Some(r) = probe.ratio {
        rescale_model_entities_in_place(doc, r);
        *scale_ratio = Some(r);
        *scale_source = probe.source;
        *coord_scale = r;
        *insunits = 4_i16;
    } else if probe.source == "multi_scale_pdf_uncalibrated" {
        *scale_source = probe.source;
    }
}

pub(crate) fn write_pdf_scale_provenance_xrecord(doc: &mut CadDocument, ratio: f64, source: &str) {
    if !ratio.is_finite() || ratio <= 0.0 || doc.header.insertion_units == 0 {
        return;
    }
    let root_handle = doc.header.named_objects_dict_handle;
    let xr_handle = doc.allocate_handle();
    let mut xr = acadrust::objects::XRecord::new();
    xr.handle = xr_handle;
    xr.owner = root_handle;
    xr.entries.push(acadrust::objects::XRecordEntry::string(1, source));
    xr.entries.push(acadrust::objects::XRecordEntry::double(40, ratio));
    doc.objects
        .insert(xr_handle, acadrust::objects::ObjectType::XRecord(xr));
    if let Some(root) = doc.named_objects_dictionary_mut() {
        root.remove("MAIYULAO_SCALE_PROVENANCE");
        root.add_entry("MAIYULAO_SCALE_PROVENANCE", xr_handle);
    }
}

/// The block record that holds the `0`-based PDF sheet `page_idx` after ingestion: page 1 is
/// `*Model_Space`, later pages are the paper-space block of their `Page N` layout.
fn pdf_sheet_owner(doc: &CadDocument, page_idx: usize) -> Option<acadrust::Handle> {
    if page_idx == 0 {
        return Some(doc.header.model_space_block_handle);
    }
    let name = format!("Page {}", page_idx + 1);
    doc.objects.values().find_map(|o| match o {
        acadrust::objects::ObjectType::Layout(l) if l.name == name && !l.block_record.is_null() => {
            Some(l.block_record)
        }
        _ => None,
    })
}

/// Whether a decoded sheet still needs the exploded-dimension fallback: no printed or graphic
/// scale, not NTS, and no viewport/multi-scale verdict that forbids calibrating it.
fn needs_dimension_scale(scale: &PdfScaleResolution) -> bool {
    !scale.is_nts && scale.ratio.is_none() && allows_dimension_scale(scale.source)
}

/// Fold a dimension-consensus probe into one sheet's scale, rescaling exactly `handles`.
fn apply_sheet_dimension_probe(
    doc: &mut CadDocument,
    probe: crate::cad_recover::dimensions::DimensionScaleProbe,
    handles: Vec<acadrust::Handle>,
    scale: &mut PdfScaleResolution,
) {
    if let Some(r) = probe.ratio {
        rescale_entities_in_place(doc, handles, r);
        scale.ratio = Some(r);
        scale.source = probe.source;
    } else if probe.source == "multi_scale_pdf_uncalibrated" {
        scale.source = probe.source;
    }
}

/// Calibrate every decoded sheet without a usable scale from its own exploded dimensions, in the
/// space it was materialized into: page 1 in `*Model_Space`, later pages in their `Page N` layout
/// (issue #1733). `SinglePage` reports the requested sheet as `primary`; `AllPages` reports page 1
/// as `primary` and page `slot + 2` as `layouts[slot]` (batches are folded in page order).
fn calibrate_pdf_sheets_by_dimensions(
    doc: &mut CadDocument,
    scope: PdfLoadScope,
    primary: &mut PdfScaleResolution,
    layouts: &mut [PdfScaleResolution],
) {
    let primary_page = match scope {
        PdfLoadScope::SinglePage(target_idx) => target_idx,
        PdfLoadScope::AllPages => 0,
    };
    let mut sheets: Vec<(usize, &mut PdfScaleResolution)> = Vec::new();
    if needs_dimension_scale(primary) {
        sheets.push((primary_page, primary));
    }
    if matches!(scope, PdfLoadScope::AllPages) {
        sheets.extend(
            layouts
                .iter_mut()
                .enumerate()
                .filter(|(_, s)| needs_dimension_scale(s))
                .map(|(slot, s)| (slot + 1, s)),
        );
    }
    if sheets.is_empty() {
        return;
    }
    // Resolve each later sheet's block record, then bucket entities by owner in one pass so a
    // long uncalibrated book does not rescan the whole document once per page.
    let owners: HashMap<usize, acadrust::Handle> = sheets
        .iter()
        .filter(|(page_idx, _)| *page_idx > 0)
        .filter_map(|(page_idx, _)| pdf_sheet_owner(doc, *page_idx).map(|h| (*page_idx, h)))
        .collect();
    let wanted: HashSet<acadrust::Handle> = owners.values().copied().collect();
    let mut by_owner: HashMap<acadrust::Handle, Vec<acadrust::Handle>> = HashMap::new();
    if !wanted.is_empty() {
        for e in doc.entities() {
            let c = e.common();
            if wanted.contains(&c.owner_handle) {
                by_owner.entry(c.owner_handle).or_default().push(c.handle);
            }
        }
    }
    for (page_idx, scale) in sheets {
        if page_idx == 0 {
            let probe = crate::cad_recover::dimensions::probe_dimension_consensus_scale(doc);
            let ms = doc.header.model_space_block_handle;
            let handles = owned_entity_handles(doc, ms);
            apply_sheet_dimension_probe(doc, probe, handles, scale);
            continue;
        }
        let Some(owner) = owners.get(&page_idx) else {
            continue;
        };
        let handles = by_owner.remove(owner).unwrap_or_default();
        let probe = crate::cad_recover::dimensions::probe_dimension_consensus_scale_of(
            handles.iter().filter_map(|h| doc.get_entity(*h)),
        );
        apply_sheet_dimension_probe(doc, probe, handles, scale);
    }
}

fn owned_entity_handles(doc: &CadDocument, owner: acadrust::Handle) -> Vec<acadrust::Handle> {
    doc.entities()
        .filter(|e| e.common().owner_handle == owner)
        .map(|e| e.common().handle)
        .collect()
}

pub(crate) fn rescale_model_entities_in_place(doc: &mut CadDocument, factor: f64) {
    if !factor.is_finite() || factor <= 0.0 || (factor - 1.0).abs() <= 1e-12 {
        return;
    }
    let handles = owned_entity_handles(doc, doc.header.model_space_block_handle);
    rescale_entities_in_place(doc, handles, factor);
}

/// Scale `handles` (entities directly owned by one space block record) about the origin.
fn rescale_entities_in_place(doc: &mut CadDocument, handles: Vec<acadrust::Handle>, factor: f64) {
    if !factor.is_finite() || factor <= 0.0 || (factor - 1.0).abs() <= 1e-12 {
        return;
    }
    let scale_xf = acadrust::types::Transform::from_scaling(Vector3::new(factor, factor, 1.0));
    for h in handles {
        let Some(ent) = doc.get_entity_mut(h) else {
            continue;
        };
        if let Some(i) = crate::expander::as_insert_mut(ent) {
            i.insert_point.x *= factor;
            i.insert_point.y *= factor;
            i.set_x_scale(i.x_scale() * factor);
            i.set_y_scale(i.y_scale() * factor);
            continue;
        }
        match ent {
            EntityType::Line(l) => {
                l.start.x *= factor;
                l.start.y *= factor;
                l.end.x *= factor;
                l.end.y *= factor;
            }
            EntityType::LwPolyline(lp) => {
                for v in &mut lp.vertices {
                    v.location = Vector2::new(v.location.x * factor, v.location.y * factor);
                    v.start_width *= factor;
                    v.end_width *= factor;
                }
                lp.constant_width *= factor;
            }
            EntityType::Circle(c) => {
                c.center.x *= factor;
                c.center.y *= factor;
                c.radius *= factor;
            }
            EntityType::Arc(a) => {
                a.center.x *= factor;
                a.center.y *= factor;
                a.radius *= factor;
            }
            EntityType::Ellipse(el) => {
                el.center.x *= factor;
                el.center.y *= factor;
                el.major_axis.x *= factor;
                el.major_axis.y *= factor;
            }
            EntityType::Spline(sp) => {
                for pt in &mut sp.control_points {
                    pt.x *= factor;
                    pt.y *= factor;
                }
                for pt in &mut sp.fit_points {
                    pt.x *= factor;
                    pt.y *= factor;
                }
            }
            EntityType::Hatch(_) => {
                ent.apply_transform(&scale_xf);
            }
            EntityType::Solid(s) => {
                for corner in [
                    &mut s.first_corner,
                    &mut s.second_corner,
                    &mut s.third_corner,
                    &mut s.fourth_corner,
                ] {
                    corner.x *= factor;
                    corner.y *= factor;
                }
            }
            EntityType::Text(t) => {
                t.insertion_point.x *= factor;
                t.insertion_point.y *= factor;
                if let Some(ref mut ap) = t.alignment_point {
                    ap.x *= factor;
                    ap.y *= factor;
                }
                t.height = (t.height * factor).max(1e-7);
            }
            _ => {}
        }
    }
}

/// Convenience entry point decoding all pages (used by standalone callers and unit tests).
#[allow(dead_code)]
pub(crate) fn load_pdf_as_cad_document(path: &Path) -> Result<PdfIngestOutcome, CadError> {
    load_pdf_as_cad_document_scoped(path, PdfLoadScope::AllPages)
}

#[cfg(test)]
mod page_units_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// Build a minimal valid PDF 1.4 document with standard Type1 Helvetica font, optional
    /// `/Rotate`, optional `/OC` OCG layer property, and optional 1x1 raster `/Image` XObject.
    fn build_minimal_pdf(
        width_pt: f64,
        height_pt: f64,
        rotate_deg: i32,
        stream: &str,
        ocg_layer: Option<&str>,
        with_image: bool,
    ) -> Vec<u8> {
        let mut objs: Vec<String> = Vec::new();
        // 1: Catalog
        objs.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
        // 2: Pages
        objs.push("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string());
        // 3: Page (placeholder, filled below)
        objs.push(String::new());
        // 4: Font F1 (Helvetica)
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
        // 5: Content stream
        objs.push(format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            stream.len(),
            stream
        ));

        let mut res_extra = String::new();
        if let Some(layer_name) = ocg_layer {
            let id = objs.len() + 1;
            objs.push(format!("<< /Type /OCG /Name ({layer_name}) >>"));
            res_extra.push_str(&format!(" /Properties << /L1 {id} 0 R >>"));
        }
        if with_image {
            let id = objs.len() + 1;
            objs.push(
                "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\x7f\nendstream"
                    .to_string(),
            );
            res_extra.push_str(&format!(" /XObject << /Im0 {id} 0 R >>"));
        }

        let rot_entry = if rotate_deg != 0 {
            format!(" /Rotate {rotate_deg}")
        } else {
            String::new()
        };
        objs[2] = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width_pt:.2} {height_pt:.2}]{rot_entry} /Resources << /Font << /F1 4 0 R >>{res_extra} >> /Contents 5 0 R >>"
        );

        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets: Vec<usize> = vec![0];
        for (idx, body) in objs.iter().enumerate() {
            offsets.push(buf.len());
            let _ = writeln!(buf, "{} 0 obj\n{}\nendobj", idx + 1, body);
        }
        let xref_pos = buf.len();
        let _ = writeln!(buf, "xref\n0 {}", objs.len() + 1);
        let _ = writeln!(buf, "0000000000 65535 f ");
        for off in offsets.iter().skip(1) {
            let _ = writeln!(buf, "{off:010} 00000 n ");
        }
        let _ = writeln!(
            buf,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF",
            objs.len() + 1,
            xref_pos
        );
        buf
    }

    fn mm_to_pt(mm: f64) -> f64 {
        mm / PT_TO_MM
    }

    fn import_clipped_page(stream: &str, rotation: i32) -> PdfExportOutcome {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.pdf");
        let pdf = build_minimal_pdf(360.0, 180.0, rotation, stream, None, true);
        std::fs::write(&path, pdf).unwrap();
        load_single_pdf_page_for_export_with_mode(
            &path, 1, PdfScaleMode::Fixed(1.0), PdfCurveMode::Native,
            PdfMaterialization { capture_images: true, ..Default::default() },
        ).unwrap()
    }

    fn import_source_page(
        stream: &str,
        materialization: PdfMaterialization,
    ) -> Result<PdfExportOutcome, CadError> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.pdf");
        let pdf = build_minimal_pdf(360., 180., 0, stream, Some("A-WALL"), false);
        std::fs::write(&path, pdf).unwrap();
        load_single_pdf_page_for_export_with_mode(
            &path, 1, PdfScaleMode::Paper, PdfCurveMode::Native, materialization,
        )
    }

    fn source_options() -> PdfMaterialization {
        PdfMaterialization { use_source_identity: true, ..Default::default() }
    }

    fn begin_source(kind: &'static str, instance: u128, part: u32) -> String {
        let bytes = crate::pdf_origin::encode(PaintOrigin { kind, instance, part }).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn pdf_origin_line_dedup_respects_instance_part_and_untagged_boundaries() {
        let first = begin_source("LINE", 1, 0);
        let second = begin_source("LINE", 2, 0);
        let part = begin_source("LINE", 1, 1);
        let line = "10 10 m 50 10 l S";
        let stream = format!(
            "/OC /L1 BDC {first} /Span BMC {line} EMC EMC {first} {line} EMC \
             {second} {line} EMC {part} {line} EMC {line} {line} EMC\n"
        );
        let legacy = import_source_page(&stream, Default::default()).unwrap();
        assert_eq!((legacy.vector_entities, legacy.source_entities), (1, 0));
        let out = import_source_page(&stream, source_options()).unwrap();
        assert_eq!((out.vector_entities, out.source_entities), (4, 3));
        assert!(out.doc.layers.get("A-WALL").unwrap().is_plottable);
        assert!(out.doc.entities().all(|e| e.common().layer == "A-WALL"));
        let saved: HashSet<_> = out.doc.entities()
            .filter_map(|e| cad_kernel::origin::saved(e.common()))
            .map(|s| (s.kind, s.instance, s.part))
            .collect();
        assert_eq!(saved, HashSet::from([("LINE", 1, 0), ("LINE", 2, 0), ("LINE", 1, 1)]));
        let all = import_source_page(&stream, PdfMaterialization {
            preserve_coincident_lines: true, ..source_options()
        }).unwrap();
        assert_eq!((all.vector_entities, all.source_entities), (6, 4));
    }

    #[test]
    fn pdf_origin_isolates_overprinted_glyphs_adjacent_text_and_round_dots() {
        let first = begin_source("TEXT", 1, 0);
        let second = begin_source("TEXT", 2, 0);
        let adjacent = begin_source("TEXT", 3, 0);
        let glyph = "BT /F1 12 Tf 50 50 Td (A) Tj ET";
        let dot = "1 J 4 w 40 10 m 40 10 l S";
        let stream = format!(
            "{first} {glyph} {glyph} {dot} {dot} EMC {second} {glyph} {dot} EMC \
             {adjacent} BT /F1 12 Tf 58 50 Td (B) Tj ET EMC\n"
        );
        let out = import_source_page(&stream, source_options()).unwrap();
        assert_eq!((out.vector_entities, out.text_entities, out.source_entities), (2, 3, 5));
        for e in out.doc.entities() {
            let saved = cad_kernel::origin::saved(e.common()).unwrap();
            assert_eq!(saved.kind, "TEXT");
            if let EntityType::Text(t) = e {
                assert_eq!(t.value, if saved.instance == 3 { "B" } else { "A" });
            }
        }
    }

    #[test]
    fn pdf_origin_preserves_printing_unless_dimension_separation_is_requested() {
        let dim = begin_source("DIMENSION", 7, 4);
        let stream = format!(
            "/OC /L1 BDC /MaiyulaoDimensionV1 BMC {dim} 10 10 m 50 10 l S EMC EMC EMC\n"
        );
        for separate_dimensions in [false, true] {
            let out = import_source_page(&stream, PdfMaterialization {
                separate_dimensions, ..source_options()
            }).unwrap();
            let entity = out.doc.entities().next().unwrap();
            let layer = out.doc.layers.get(&entity.common().layer).unwrap();
            assert_eq!(layer.is_plottable, !separate_dimensions);
            assert_eq!(out.dimension_layer.is_some(), separate_dimensions);
            assert_eq!(cad_kernel::origin::saved(entity.common()).unwrap().kind, "DIMENSION");
        }
    }

    #[test]
    fn pdf_origin_malformed_nested_and_unbalanced_tags_fail_only_in_strict_mode() {
        let first = begin_source("LINE", 1, 0);
        let second = begin_source("LINE", 2, 0);
        let line = "10 10 m 50 10 l S";
        let conflict = begin_source("DIMENSION", 1, 1);
        for stream in [
            format!("{first} {line} EMC {conflict} {line} EMC\n"),
            format!("/MaiyulaoOriginV1 << /K /LINE >> BDC {line} EMC\n"),
            format!("/MaiyulaoOriginV1 BMC {line} EMC\n"),
            format!("{first} {second} {line} EMC EMC\n"),
            format!("{first} {line}\n"),
            format!("{line} EMC\n"),
        ] {
            assert!(import_source_page(&stream, source_options()).is_err(), "{stream}");
            let plain = import_source_page(&stream, Default::default()).unwrap();
            assert_eq!((plain.vector_entities, plain.source_entities), (1, 0));
        }
        let unknown = format!("/MaiyulaoOriginV10 BMC {line} EMC\n");
        let out = import_source_page(&unknown, source_options()).unwrap();
        assert_eq!((out.vector_entities, out.source_entities), (1, 0));
    }

    #[test]
    fn dimension_wrapper_splits_before_dedup_only_on_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roles.pdf");
        let load = |stream: &str, separate_dimensions| {
            std::fs::write(&path, build_minimal_pdf(360., 180., 0, stream, None, true)).unwrap();
            load_single_pdf_page_for_export_with_mode(
                &path, 1, PdfScaleMode::Paper, PdfCurveMode::Native,
                PdfMaterialization { separate_dimensions, ..Default::default() },
            )
        };
        let line = "10 10 m 50 10 l S";
        let stream = format!("/MaiyulaoDimensionV1 BMC /Span BMC {line} EMC EMC {line}\n");
        let plain = load(&stream, false).unwrap();
        assert!(plain.dimension_layer.is_none());
        assert_eq!(plain.vector_entities, 1);
        let split = load(&stream, true).unwrap();
        assert_eq!(split.vector_entities, 2);
        let name = split.dimension_layer.unwrap();
        assert!(!split.doc.layers.get(&name).unwrap().is_plottable);
        assert!(split.doc.layers.get("0").unwrap().is_plottable);
        let other = load(&stream.replace("DimensionV1", "DimensionV10"), true).unwrap();
        assert!(other.dimension_layer.is_none());
        assert_eq!(other.vector_entities, 1);
        assert!(load(&format!("/MaiyulaoDimensionV1 BMC {line}\n"), true).is_err());
    }

    #[test]
    fn coincident_lines_are_preserved_only_when_requested() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repeated.pdf");
        let stream = "10 10 m 50 10 l S 50 10 m 10 10 l S 10 11 m 50 11 l S\n";
        std::fs::write(&path, build_minimal_pdf(360., 180., 0, stream, None, false)).unwrap();
        for (preserve_coincident_lines, count) in [(false, 2), (true, 3)] {
            let out = load_single_pdf_page_for_export_with_mode(
                &path, 1, PdfScaleMode::Paper, PdfCurveMode::Native,
                PdfMaterialization { preserve_coincident_lines, ..Default::default() },
            ).unwrap();
            assert_eq!(out.vector_entities, count);
            assert_eq!(out.entity_stream_order.len(), count);
            assert!(out.dimension_layer.is_none());
        }
    }

    #[test]
    fn dimension_wrapper_preserves_coincident_strokes_on_distinct_source_layers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("layers.pdf");
        let run = "/MaiyulaoDimensionV1 BMC 10 10 m 50 10 l S EMC";
        let stream = format!("{run} /OC /L1 BDC {run} EMC\n");
        std::fs::write(&path, build_minimal_pdf(360., 180., 0, &stream, Some("pdf-dim-0"), false)).unwrap();
        let split = load_single_pdf_page_for_export_with_mode(
            &path, 1, PdfScaleMode::Paper, PdfCurveMode::Native,
            PdfMaterialization { separate_dimensions: true, ..Default::default() },
        ).unwrap();
        assert_eq!(split.vector_entities, 2);
        assert_eq!(split.dimension_layer.as_deref(), Some("PDF-DIM-1"));
    }

    #[test]
    fn native_import_cuts_a_long_bezier_stroke_into_splines_libredwg_can_read_1285() {
        // One stroked subpath of 3848 cubic segments, as on the WSDOT j75.50/j75.55 drawings.
        let n = 3848usize;
        let step = 340.0 / n as f64;
        let mut stream = String::from("1 w 10 90 m\n");
        for i in 0..n {
            let x0 = 10.0 + i as f64 * step;
            let amp = if i % 2 == 0 { 20.0 } else { -20.0 };
            stream.push_str(&format!(
                "{:.4} {:.4} {:.4} {:.4} {:.4} {:.4} c\n",
                x0 + 0.3 * step, 90.0 + amp, x0 + 0.7 * step, 90.0 - amp, x0 + step, 90.0
            ));
        }
        stream.push_str("S\n");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long_curve.pdf");
        std::fs::write(&path, build_minimal_pdf(360.0, 180.0, 0, &stream, None, false)).unwrap();

        let nat = load_single_pdf_page_for_export(&path, 1, PdfScaleMode::Paper, PdfCurveMode::Native)
            .expect("export native long curve");
        let splines: Vec<_> = nat.doc.entities().filter_map(|e| match e {
            EntityType::Spline(sp) => Some(sp),
            _ => None,
        }).collect();
        assert_eq!(splines.len(), 2, "3848 segments need two splines under the knot limit");
        let mut segs = 0usize;
        for sp in &splines {
            assert!(sp.knots.len() <= crate::pdf_curves::MAX_SPLINE_KNOTS, "{} knots", sp.knots.len());
            assert_eq!(sp.knots.len(), sp.control_points.len() + 4);
            assert!(!sp.flags.closed);
            segs += (sp.control_points.len() - 1) / 3;
        }
        assert_eq!(segs, n, "no segment is lost or flattened");
        let (a, b) = (&splines[0], &splines[1]);
        let same = |p: &Vector3, q: &Vector3| p.x == q.x && p.y == q.y && p.z == q.z;
        assert!(
            same(a.control_points.last().unwrap(), &b.control_points[0])
                || same(b.control_points.last().unwrap(), &a.control_points[0]),
            "pieces meet at a shared control point"
        );
        assert!(!nat.doc.entities().any(|e| matches!(e, EntityType::LwPolyline(_) | EntityType::Line(_))));

        // A short curve on the same page still comes back as one spline.
        let short = "1 w 10 90 m 40 120 70 60 100 90 c S";
        std::fs::write(&path, build_minimal_pdf(360.0, 180.0, 0, short, None, false)).unwrap();
        let one = load_single_pdf_page_for_export(&path, 1, PdfScaleMode::Paper, PdfCurveMode::Native)
            .expect("export native short curve");
        let counts: Vec<_> = one.doc.entities().filter_map(|e| match e {
            EntityType::Spline(sp) => Some(sp.knots.len()),
            _ => None,
        }).collect();
        assert_eq!(counts, vec![8]);
    }

    #[test]
    fn page_clip_limits_length_before_scaling_and_respects_rotation() {
        for angle in [0, 90, 180, 270] {
            for stream in ["0 90 m 360 90 l S", "-360 90 m 720 90 l S"] {
                let out = import_clipped_page(stream, angle);
                assert_eq!(out.vector_entities, 1);
                let line = out.doc.entities().find_map(|e| match e {
                    EntityType::Line(l) => Some(l),
                    _ => None,
                }).unwrap();
                let dx = line.end.x - line.start.x;
                let dy = line.end.y - line.start.y;
                assert!((dx.hypot(dy) - 127.0).abs() < 1e-6, "{angle}: {dx}, {dy}");
            }
        }
    }

    #[test]
    fn page_clip_intersects_nested_clips_and_restores_graphics_state() {
        let stream = "q -180 0 360 180 re W n
            -360 15 m 720 15 l S
            q 240 0 120 180 re W n 240 0 m 240 180 l S Q Q
            q 400 0 100 180 re W n 400 0 m 400 180 l S Q
            -360 45 m 720 45 l S
            BT /F1 9 Tf 450 100 Td (OFFPAGE) Tj ET
            BT /F1 9 Tf 30 100 Td (INSIDE) Tj ET
            q 40 0 0 20 420 50 cm /Im0 Do Q
            q 40 0 0 20 340 50 cm /Im0 Do Q";
        let out = import_clipped_page(stream, 0);
        let mut lengths: Vec<_> = out.doc.entities().filter_map(|e| match e {
            EntityType::Line(l) => Some((l.end.x - l.start.x).abs()),
            _ => None,
        }).collect();
        lengths.sort_by(f64::total_cmp);
        assert_eq!(lengths.len(), 2);
        assert!((lengths[0] - 63.5).abs() < 1e-6);
        assert!((lengths[1] - 127.0).abs() < 1e-6);
        assert_eq!(out.text_entities, 1);
        assert!(out.doc.entities().any(|e| matches!(e, EntityType::Text(t) if t.value == "INSIDE")));
        assert_eq!(out.images.len(), 1);
        assert_eq!(out.raster_images, 1);
        assert!((out.images[0].clip_rect.unwrap().x1 - 127.0).abs() < 1e-6);
    }

    /// Visible stroke pieces as `(x_min, x_max, length)` in paper mm, sorted by x.
    fn stroke_pieces(out: &PdfExportOutcome) -> Vec<(f64, f64, f64)> {
        let mut pieces: Vec<(f64, f64, f64)> = out.doc.entities().filter_map(|e| match e {
            EntityType::Line(l) => Some((
                l.start.x.min(l.end.x),
                l.start.x.max(l.end.x),
                (l.end.x - l.start.x).hypot(l.end.y - l.start.y),
            )),
            EntityType::LwPolyline(p) => {
                let xs: Vec<f64> = p.vertices.iter().map(|v| v.location.x).collect();
                let mut pts: Vec<(f64, f64)> = p.vertices.iter().map(|v| (v.location.x, v.location.y)).collect();
                if p.is_closed {
                    pts.push(pts[0]);
                }
                let len = pts.windows(2).map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1)).sum();
                Some((xs.iter().copied().fold(f64::INFINITY, f64::min), xs.iter().copied().fold(f64::NEG_INFINITY, f64::max), len))
            }
            _ => None,
        }).collect();
        // Exact boolean clips snap to i_overlay's integer grid (~1e-7 mm), so order on a 1 nm key.
        let key = |v: f64| (v * 1e6).round();
        pieces.sort_by(|a, b| key(a.0).total_cmp(&key(b.0)).then(key(a.1).total_cmp(&key(b.1))));
        pieces
    }

    /// Import `stream` and require exactly the visible x-spans `want_pt` (PDF points), their
    /// count, positions and summed length, with every clip applied exactly.
    fn assert_visible_spans(stream: &str, want_pt: &[(f64, f64)]) {
        let out = import_clipped_page(stream, 0);
        let got = stroke_pieces(&out);
        assert_eq!(got.len(), want_pt.len(), "{stream}: {got:?}");
        for (g, w) in got.iter().zip(want_pt) {
            let ok = (g.0 - w.0 * PT_TO_MM).abs() < 1e-6 && (g.1 - w.1 * PT_TO_MM).abs() < 1e-6;
            assert!(ok, "{stream}: {got:?} vs {want_pt:?} pt");
        }
        let total: f64 = got.iter().map(|p| p.2).sum();
        let want: f64 = want_pt.iter().map(|w| (w.1 - w.0) * PT_TO_MM).sum();
        assert!((total - want).abs() < 1e-6, "{stream}: {total} mm vs {want} mm");
        assert_eq!(out.approximate_clips, 0, "{stream}");
    }

    #[test]
    fn non_rectangular_clips_split_strokes_without_bridging_holes_or_gaps() {
        // #896: Poppler/Ghostscript show 144 pt of the 252 pt line; the bbox clip kept 216 pt.
        let line = "2 w 18 72 m 270 72 l S";
        let holed = [(36.0, 108.0), (180.0, 252.0)];
        let ccw_outer_cw_inner = "36 36 m 252 36 l 252 144 l 36 144 l h 108 54 m 108 126 l 180 126 l 180 54 l h";
        let cases: [(String, &[(f64, f64)]); 7] = [
            (format!("36 36 216 108 re 108 54 72 72 re W* n {line}"), &holed),
            (format!("36 36 216 108 re 108 54 72 72 re W n {line}"), &[(36.0, 252.0)]),
            (format!("{ccw_outer_cw_inner} W n {line}"), &holed),
            (format!("{ccw_outer_cw_inner} W* n {line}"), &holed),
            (format!("36 36 72 108 re 180 36 72 108 re W n {line}"), &holed),
            (format!("36 36 m 252 36 l 144 144 l h W n {line}"), &[(72.0, 216.0)]),
            (format!("36 36 216 108 re W n {line}"), &[(36.0, 252.0)]),
        ];
        for (stream, want) in &cases {
            assert_visible_spans(stream, want);
        }
    }

    #[test]
    fn exact_clip_restores_on_q_q_and_nests_by_intersection() {
        assert_visible_spans(
            "q 36 36 216 108 re 108 54 72 72 re W* n 2 w 18 72 m 270 72 l S Q 18 160 m 270 160 l S",
            &[(18.0, 270.0), (36.0, 108.0), (180.0, 252.0)],
        );
        assert_visible_spans(
            "q 36 36 216 108 re W n q 0 0 360 180 re 108 54 72 72 re W* n 18 72 m 270 72 l S Q \
             18 100 m 270 100 l S Q",
            &[(36.0, 108.0), (36.0, 252.0), (180.0, 252.0)],
        );
    }

    #[test]
    fn exact_clip_keeps_visible_shapes_whole_and_cuts_fills_closed_strokes_and_text() {
        let hole = "36 36 216 108 re 108 54 72 72 re W* n";
        let inside = import_clipped_page(&format!("{hole} 50 50 m 90 50 l 90 70 l 50 70 l h S"), 0);
        let outline = inside.doc.entities().find_map(|e| match e {
            EntityType::LwPolyline(p) => Some(p),
            _ => None,
        }).unwrap();
        assert!(outline.is_closed && outline.vertices.len() == 4);

        let wrapped = import_clipped_page(&format!("{hole} 90 60 m 200 60 l 200 70 l 90 70 l h S"), 0);
        let mut lens: Vec<f64> = stroke_pieces(&wrapped).iter().map(|p| p.2 / PT_TO_MM).collect();
        lens.sort_by(f64::total_cmp);
        assert_eq!(lens.len(), 2, "{lens:?}");
        assert!((lens[0] - 46.0).abs() < 1e-6 && (lens[1] - 50.0).abs() < 1e-6, "{lens:?}");
        assert!(wrapped.doc.entities().all(|e| !matches!(e, EntityType::LwPolyline(p) if p.is_closed)));

        let fill = import_clipped_page(&format!("{hole} 20 20 300 140 re f"), 0);
        let hatches: Vec<_> = fill.doc.entities().filter_map(|e| match e {
            EntityType::Hatch(h) => Some(h),
            _ => None,
        }).collect();
        assert_eq!(hatches.len(), 1);
        assert_eq!(hatches[0].paths.len(), 2);
        assert!(hatches[0].paths.iter().any(|p| p.flags.is_external()));

        let text = import_clipped_page(
            &format!("{hole} BT /F1 12 Tf 130 80 Td (HOLE) Tj ET BT /F1 12 Tf 50 80 Td (KEPT) Tj ET"),
            0,
        );
        assert!(text.doc.entities().any(|e| matches!(e, EntityType::Text(t) if t.value == "KEPT")));
        assert!(!text.doc.entities().any(|e| matches!(e, EntityType::Text(t) if t.value.contains("HOLE"))));
    }

    #[test]
    fn page_clip_does_not_create_strokes_along_the_page_edge() {
        let out = import_clipped_page("-30 10 60 40 re B", 0);
        assert!(out.doc.entities().any(|e| matches!(e, EntityType::Hatch(_))));
        let outline = out.doc.entities().find_map(|e| match e {
            EntityType::LwPolyline(p) => Some(p),
            _ => None,
        }).unwrap();
        assert!(!outline.is_closed);
        assert_eq!(outline.vertices.len(), 4);
        assert!(outline.vertices[0].location.x.abs() < 1e-6);
        assert!(outline.vertices[3].location.x.abs() < 1e-6);

        let curve = import_clipped_page("-90 30 m 30 100 120 80 180 30 c S", 0);
        let clipped = curve.doc.entities().find_map(|e| match e {
            EntityType::LwPolyline(p) => Some(p),
            _ => None,
        }).unwrap();
        assert!(!clipped.is_closed);
        assert!(clipped.vertices.iter().all(|v| v.location.x >= -1e-6));
    }

    #[test]
    fn pdf_ingest_metric_1_to_100_calibrates_and_extracts_exact_room() {
        // Draw a 5m x 4m room at SCALE 1:100 (50mm x 40mm on paper) with 2mm (200mm real)
        // filled walls and a 9mm (900mm real) doorway opening in the bottom wall.
        let r = |x0: f64, y0: f64, w: f64, h: f64| {
            format!(
                "{:.4} {:.4} {:.4} {:.4} re f\n",
                mm_to_pt(x0),
                mm_to_pt(y0),
                mm_to_pt(w),
                mm_to_pt(h)
            )
        };
        let mut s = String::from("0 0 0 rg\n");
        // Bottom wall split by 9mm doorway at x=120..129
        s.push_str(&r(100.0, 100.0, 20.0, 2.0));
        s.push_str(&r(129.0, 100.0, 25.0, 2.0));
        // Top wall (interior y=102..142 -> 40mm = 4.0m)
        s.push_str(&r(100.0, 142.0, 54.0, 2.0));
        // Left & right walls (interior x=102..152 -> 50mm = 5.0m)
        s.push_str(&r(100.0, 100.0, 2.0, 44.0));
        s.push_str(&r(152.0, 100.0, 2.0, 44.0));
        // Room label + scale note
        s.push_str(&format!(
            "BT /F1 10 Tf {:.2} {:.2} Td (OFFICE) Tj ET\n",
            mm_to_pt(120.0),
            mm_to_pt(120.0)
        ));
        s.push_str(&format!(
            "BT /F1 9 Tf {:.2} {:.2} Td (SCALE 1:100 @ A1) Tj ET\n",
            mm_to_pt(20.0),
            mm_to_pt(20.0)
        ));

        let pdf_bytes = build_minimal_pdf(mm_to_pt(841.0), mm_to_pt(594.0), 0, &s, None, false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metric_room.pdf");
        std::fs::write(&path, pdf_bytes).unwrap();

        let out = load_pdf_as_cad_document(&path).expect("load metric PDF");
        assert!(!out.is_raster_only);
        assert_eq!(out.scale_ratio, Some(100.0));
        assert_eq!(out.scale_source, "printed_scale");
        assert_eq!(out.doc.header.insertion_units, 4);

        // Negative control: the exact same `SCALE 1:100 @ A1` text on a 300x200 mm page abstains.
        let wrong_sheet = build_minimal_pdf(mm_to_pt(300.0), mm_to_pt(200.0), 0, &s, None, false);
        let wrong_path = dir.path().join("metric_room_wrong_sheet.pdf");
        std::fs::write(&wrong_path, wrong_sheet).unwrap();
        let wrong_out = load_pdf_as_cad_document(&wrong_path).expect("load mismatched-sheet PDF");
        assert_eq!(wrong_out.scale_ratio, None);
        assert_eq!(wrong_out.scale_source, "uncalibrated");

        #[cfg(feature = "domain-packs")]
        {
            let rooms = crate::domains::aec_rooms::extract_virtual_rooms_rs(
                path.to_str().unwrap(),
                "Model",
                false,
                None,
            )
            .expect("extract rooms");
            assert_eq!(rooms.virtual_rooms.len(), 1, "rooms={:?}", rooms.virtual_rooms);
            let area = rooms.virtual_rooms[0].area_m2.expect("area_m2");
            assert!((area - 20.0).abs() < 0.05, "expected 20.0 m2, got {area}");
            assert!(rooms.virtual_rooms[0].labels.iter().any(|l| l == "OFFICE"));
        }
    }

    #[test]
    fn pdf_ingest_imperial_rotated_and_ocg_layer_preserved() {
        let stream = format!(
            "/OC /L1 BDC\n0 0 0 RG 1 w {:.2} {:.2} m {:.2} {:.2} l S\nEMC\n\
             BT /F1 9 Tf {:.2} {:.2} Td (SCALE: 1/8\" = 1'-0\") Tj ET\n",
            mm_to_pt(10.0),
            mm_to_pt(10.0),
            mm_to_pt(50.0),
            mm_to_pt(10.0),
            mm_to_pt(20.0),
            mm_to_pt(30.0)
        );
        let pdf_bytes = build_minimal_pdf(
            mm_to_pt(200.0),
            mm_to_pt(150.0),
            90,
            &stream,
            Some("A-WALL"),
            false,
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("imperial_ocg.pdf");
        std::fs::write(&path, pdf_bytes).unwrap();

        let out = load_pdf_as_cad_document(&path).expect("load imperial PDF");
        let texts: Vec<String> = out
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Text(t) => Some(t.value.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(out.scale_ratio, Some(96.0), "texts={texts:?}");
        assert_eq!(out.doc.header.insertion_units, 4);
        assert!(
            out.doc.entities().any(|e| e.common().layer == "A-WALL"),
            "expected OCG layer A-WALL to be preserved"
        );
    }

    #[test]
    fn pdf_ingest_graphic_scale_bar_only_resolves_1_to_200() {
        // 0..5..10 METRES with 25mm per 5m -> 1:200
        let stream = format!(
            "0 0 0 RG 0.8 w {:.2} {:.2} m {:.2} {:.2} l S\n\
             BT /F1 8 Tf {:.2} {:.2} Td (0) Tj ET\n\
             BT /F1 8 Tf {:.2} {:.2} Td (5) Tj ET\n\
             BT /F1 8 Tf {:.2} {:.2} Td (10) Tj ET\n\
             BT /F1 8 Tf {:.2} {:.2} Td (METRES) Tj ET\n\
             BT /F1 9 Tf {:.2} {:.2} Td (SEE GRAPHIC SCALE) Tj ET\n",
            mm_to_pt(20.0),
            mm_to_pt(30.0),
            mm_to_pt(70.0),
            mm_to_pt(30.0),
            mm_to_pt(20.0),
            mm_to_pt(34.0),
            mm_to_pt(45.0),
            mm_to_pt(34.0),
            mm_to_pt(70.0),
            mm_to_pt(34.0),
            mm_to_pt(42.0),
            mm_to_pt(24.0),
            mm_to_pt(20.0),
            mm_to_pt(10.0),
        );
        let pdf_bytes = build_minimal_pdf(mm_to_pt(150.0), mm_to_pt(100.0), 0, &stream, None, false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scale_bar.pdf");
        std::fs::write(&path, pdf_bytes).unwrap();

        let out = load_pdf_as_cad_document(&path).expect("load scale bar PDF");
        assert_eq!(out.scale_ratio, Some(200.0));
        assert_eq!(out.scale_source, "graphic_scale_bar");
        assert_eq!(out.doc.header.insertion_units, 4);
    }

    #[test]
    fn pdf_ingest_nts_and_raster_only_fail_closed_and_annotate_rejected() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Explicit NTS PDF must stay uncalibrated (insertion_units=0, is_nts=true).
        let nts_stream = format!(
            "0 0 0 RG 1 w {:.2} {:.2} {:.2} {:.2} re S\n\
             BT /F1 10 Tf {:.2} {:.2} Td (SCALE: NTS) Tj ET\n",
            mm_to_pt(20.0),
            mm_to_pt(20.0),
            mm_to_pt(40.0),
            mm_to_pt(30.0),
            mm_to_pt(20.0),
            mm_to_pt(10.0)
        );
        let nts_path = dir.path().join("nts.pdf");
        std::fs::write(
            &nts_path,
            build_minimal_pdf(mm_to_pt(120.0), mm_to_pt(100.0), 0, &nts_stream, None, false),
        )
        .unwrap();
        let nts_out = load_pdf_as_cad_document(&nts_path).expect("load NTS PDF");
        assert!(nts_out.is_nts);
        assert_eq!(nts_out.scale_ratio, None);
        assert_eq!(nts_out.doc.header.insertion_units, 0);

        // 2. Raster-only scanned PDF must flag is_raster_only=true and insertion_units=0.
        let raster_stream = "q 100 0 0 100 10 10 cm /Im0 Do Q\n";
        let raster_path = dir.path().join("scan.pdf");
        std::fs::write(
            &raster_path,
            build_minimal_pdf(200.0, 200.0, 0, raster_stream, None, true),
        )
        .unwrap();
        let raster_out = load_pdf_as_cad_document(&raster_path).expect("load raster PDF");
        assert!(raster_out.is_raster_only);
        assert_eq!(raster_out.raster_images, 1);
        assert_eq!(raster_out.doc.header.insertion_units, 0);

        // 3. Writeback (annotate) must reject PDF input as read-only UNSUPPORTED_FORMAT.
        let out_dxf = dir.path().join("out.dxf");
        let err = crate::health_annotate::annotate_review_dxf_typed(
            nts_path.to_str().unwrap(),
            out_dxf.to_str().unwrap(),
            &[],
            &crate::health_annotate::AnnotateReviewOpts::default(),
        )
        .unwrap_err();
        assert_eq!(err.code(), crate::CadErrorCode::UnsupportedFormat);
    }

    #[test]
    fn pdf_ingest_searchable_overlay_preserves_unrelated_geometry() {
        let line = begin_source("LINE", 11, 0);
        let text = begin_source("TEXT", 12, 0);
        let stream = format!(
            "{line} 20 21 m 23 21 l S EMC {text} BT 3 Tr /F1 12 Tf 20 20 Td (A) Tj ET EMC"
        );
        for options in [PdfMaterialization::default(), source_options()] {
            let result = import_source_page(&stream, options).unwrap();
            assert_eq!((result.vector_entities, result.text_entities), (1, 1));
        }
    }

    #[test]
    fn pdf_ingest_shx_replacement_is_scoped_to_one_trusted_marked_run() {
        let text = begin_source("TEXT", 7, 0);
        let path = begin_source("LINE", 9, 0);
        let stream = format!(
            "{text} 21 21 m 22 21 l S EMC {path} 22 22 m 23 22 l S EMC \
             {text} 20 20 m 22 24 l S q /Invisible gs BT /F1 12 Tf 20 20 Td (A) Tj ET Q EMC"
        );
        let mut pdf = lopdf::Document::load_mem(&build_minimal_pdf(
            360., 180., 0, &stream, None, false,
        )).unwrap();
        let page = pdf.get_pages()[&1];
        let resources = pdf.get_dictionary_mut(page).unwrap()
            .get_mut(b"Resources").unwrap().as_dict_mut().unwrap();
        use lopdf::dictionary;
        resources.set("ExtGState", dictionary! { "Invisible" => dictionary! { "ca" => 0 } });
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("shx.pdf");
        pdf.save(&file).unwrap();
        let read = |options| load_single_pdf_page_for_export_with_mode(
            &file, 1, PdfScaleMode::Paper, PdfCurveMode::Native, options,
        ).unwrap();
        let plain = read(PdfMaterialization::default());
        assert_eq!((plain.vector_entities, plain.text_entities), (3, 0));
        let trusted = read(source_options());
        assert_eq!((trusted.vector_entities, trusted.text_entities), (2, 1));
        let mut lines: Vec<_> = trusted.doc.entities()
            .filter_map(|e| match e {
                EntityType::Line(_) => cad_kernel::origin::saved(e.common()).map(|s| s.instance),
                _ => None,
            })
            .collect();
        lines.sort_unstable();
        assert_eq!(lines, [7, 9]);
    }

    #[test]
    fn pdf_ingest_autocad_tr3_invisible_text_overlay_extracted() {
        // AutoCAD `DWG To PDF.pc3` emits SHX fonts as vector strokes + `3 Tr` invisible
        // searchable Unicode text overlay. Ensure text and scale notes are preserved.
        let stream = format!(
            "0 0 0 RG 1 w {:.2} {:.2} m {:.2} {:.2} l S\n\
             BT 3 Tr /F1 9 Tf {:.2} {:.2} Td (SCALE 1:100) Tj ET\n\
             BT 3 Tr /F1 9 Tf {:.2} {:.2} Td (ROOM 101) Tj ET\n",
            mm_to_pt(10.0),
            mm_to_pt(10.0),
            mm_to_pt(50.0),
            mm_to_pt(10.0),
            mm_to_pt(20.0),
            mm_to_pt(20.0),
            mm_to_pt(20.0),
            mm_to_pt(40.0),
        );
        let pdf_bytes = build_minimal_pdf(mm_to_pt(120.0), mm_to_pt(100.0), 0, &stream, None, false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autocad_tr3.pdf");
        std::fs::write(&path, pdf_bytes).unwrap();

        let out = load_pdf_as_cad_document(&path).expect("load AutoCAD 3 Tr PDF");
        assert_eq!(out.scale_ratio, Some(100.0));
        assert_eq!(out.doc.header.insertion_units, 4);
        assert!(out.doc.entities().any(|e| matches!(
            e,
            EntityType::Text(t) if t.value.contains("ROOM 101")
        )));
    }

    #[test]
    fn pdf_ingest_stroked_text_and_raster_emit_vlm_escalation_hints() {
        // Dense vector sheet (220 strokes) with zero searchable text layer triggers
        // `stroked_text_suspected` and maps to a VLM escalation `degraded_hints` message.
        let mut stream = String::from("0 0 0 RG 0.5 w\n");
        for i in 0..220 {
            let x = 10.0 + (i % 20) as f64 * 4.0;
            let y = 10.0 + (i / 20) as f64 * 4.0;
            stream.push_str(&format!("{x:.1} {y:.1} m {:.1} {y:.1} l S\n", x + 2.5));
        }
        let pdf_bytes = build_minimal_pdf(200.0, 200.0, 0, &stream, None, false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stroked_text.pdf");
        std::fs::write(&path, pdf_bytes).unwrap();

        let out = load_pdf_as_cad_document(&path).expect("load stroked-text PDF");
        assert!(!out.is_raster_only);
        assert!(out.stroked_text_suspected);
        assert_eq!(out.doc.header.insertion_units, 0);

        let c_stroked = cad_plugin_api::reason_codes::classify("pdf_stroked_text_no_text_layer");
        assert_eq!(c_stroked.as_str(), "pdf_stroked_text_no_text_layer");
        assert!(c_stroked.message().contains("VLM"));

        let c_raster = cad_plugin_api::reason_codes::classify("raster_only_pdf(3)");
        assert_eq!(c_raster.as_str(), "raster_only_pdf");
        assert!(c_raster.message().contains("VLM"));
    }

    #[test]
    fn pdf_ingest_hybrid_stroked_text_with_titleblock_strings_is_detected_by_ratio() {
        // Simulate a real-world hybrid stroked-text sheet: 1,200 glyph-sized vector strokes
        // alongside 2 titleblock strings (`< 0.002` text-per-stroke ratio, no scale note).
        let mut stream = String::from("0 0 0 RG 0.4 w\n");
        for i in 0..1_200 {
            let x = 10.0 + (i % 40) as f64 * 3.0;
            let y = 10.0 + (i / 40) as f64 * 3.0;
            stream.push_str(&format!("{x:.1} {y:.1} m {:.1} {y:.1} l S\n", x + 2.0));
        }
        stream.push_str("BT /F1 8 Tf 15 15 Td (PROJECT A) Tj ET\n");
        stream.push_str("BT /F1 8 Tf 15 25 Td (REV 01) Tj ET\n");
        let pdf_bytes = build_minimal_pdf(200.0, 200.0, 0, &stream, None, false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hybrid_stroked.pdf");
        std::fs::write(&path, pdf_bytes).unwrap();

        let out = load_pdf_as_cad_document_scoped(&path, PdfLoadScope::SinglePage(0))
            .expect("load hybrid stroked PDF");
        assert!(out.stroked_text_suspected);
        assert_eq!(out.doc.header.insertion_units, 0);
    }

    #[test]
    fn pdf_ingest_on_demand_single_page_jumps_past_100_and_all_pages_runs_in_parallel() {
        // Build a 150-page synthetic PDF where page 120 carries a unique marker and scale.
        // Verifies: (1) full 150-page catalog with zero 100-page truncation, (2) SinglePage(119)
        // decodes ONLY Page 120 on demand, (3) AllPages streams cleanly in parallel via rayon.
        let total_pages = 150usize;
        let mut objs: Vec<String> = Vec::new();
        objs.push("<< /Type /Catalog /Pages 2 0 R >>".to_string()); // 1
        let kids: String = (0..total_pages)
            .map(|i| format!("{} 0 R", 4 + i * 2))
            .collect::<Vec<_>>()
            .join(" ");
        objs.push(format!("<< /Type /Pages /Kids [{kids}] /Count {total_pages} >>")); // 2
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string()); // 3
        for i in 0..total_pages {
            let page_obj = 4 + i * 2;
            let content_obj = page_obj + 1;
            let stream = if i == 119 {
                "0 0 0 RG 1 w 10 10 m 50 10 l S\nBT /F1 9 Tf 15 20 Td (PAGE120_MARKER) Tj ET\nBT /F1 9 Tf 15 35 Td (SCALE 1:50) Tj ET\n".to_string()
            } else {
                format!("0 0 0 RG 1 w 10 10 m 20 10 l S\nBT /F1 9 Tf 15 20 Td (P{}) Tj ET\n", i + 1)
            };
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 150] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj} 0 R >>"
            ));
            objs.push(format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                stream.len(),
                stream
            ));
        }
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets: Vec<usize> = vec![0];
        for (idx, body) in objs.iter().enumerate() {
            offsets.push(buf.len());
            let _ = writeln!(buf, "{} 0 obj\n{}\nendobj", idx + 1, body);
        }
        let xref_pos = buf.len();
        let _ = writeln!(buf, "xref\n0 {}", objs.len() + 1);
        let _ = writeln!(buf, "0000000000 65535 f ");
        for off in offsets.iter().skip(1) {
            let _ = writeln!(buf, "{off:010} 00000 n ");
        }
        let _ = writeln!(
            buf,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF",
            objs.len() + 1,
            xref_pos
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book_150p.pdf");
        std::fs::write(&path, buf).unwrap();

        // 1. On-demand jump straight to Page 120 (0-based index 119)
        let scope = PdfLoadScope::from_layout_arg("Page 120");
        assert_eq!(scope, PdfLoadScope::SinglePage(119));
        let single = load_pdf_as_cad_document_scoped(&path, scope).expect("load Page 120");
        assert_eq!(single.page_count, 150);
        assert!(!single.truncated_pages);
        assert_eq!(single.scale_ratio, Some(50.0));
        // Only Page 120's entities were decoded (1 line + 2 texts), NOT all 150 pages!
        assert_eq!(single.vector_entities, 1);
        assert_eq!(single.text_entities, 2);
        assert!(single.doc.entities().any(|e| matches!(
            e,
            EntityType::Text(t) if t.value.contains("PAGE120_MARKER")
        )));
        assert!(!single.doc.entities().any(|e| matches!(
            e,
            EntityType::Text(t) if t.value == "P1"
        )));

        // 2. Parallel AllPages decodes all 150 pages cleanly via rayon
        let all = load_pdf_as_cad_document_scoped(&path, PdfLoadScope::AllPages)
            .expect("load all 150 pages");
        assert_eq!(all.page_count, 150);
        assert!(!all.truncated_pages);
        assert_eq!(all.vector_entities, 150);
        assert!(all.doc.entities().any(|e| matches!(
            e,
            EntityType::Text(t) if t.value.contains("PAGE120_MARKER")
        )));
    }

    #[test]
    fn pr1_q_flood_white_mask_clip_stroked_scale_and_hybrid_guards() {
        let dir = tempfile::tempdir().unwrap();

        // 1. 10,000 nested `q` tokens must fail cleanly via CadError instead of aborting.
        let q_stream = format!("{} Q", "q ".repeat(10_000));
        let q_path = dir.path().join("q_flood.pdf");
        std::fs::write(&q_path, build_minimal_pdf(200.0, 200.0, 0, &q_stream, None, false)).unwrap();
        let err = load_pdf_as_cad_document(&q_path).unwrap_err();
        assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit);

        // 2. Hybrid PDF (full-page raster + small vector stamp + scale note).
        let hyb_stream = format!(
            "q {:.2} 0 0 {:.2} 0 0 cm /Im0 Do Q\n\
             0 0 0 RG 1 w {:.2} {:.2} {:.2} {:.2} re S\n\
             BT /F1 9 Tf {:.2} {:.2} Td (SCALE 1:100) Tj ET\n",
            mm_to_pt(200.0),
            mm_to_pt(150.0),
            mm_to_pt(10.0),
            mm_to_pt(10.0),
            mm_to_pt(20.0),
            mm_to_pt(10.0),
            mm_to_pt(15.0),
            mm_to_pt(15.0),
        );
        let hyb_path = dir.path().join("hybrid.pdf");
        std::fs::write(
            &hyb_path,
            build_minimal_pdf(mm_to_pt(200.0), mm_to_pt(150.0), 0, &hyb_stream, None, true),
        )
        .unwrap();
        let hyb = load_pdf_as_cad_document(&hyb_path).expect("load hybrid PDF");
        assert!(!hyb.is_raster_only);
        assert!(hyb.has_raster_underlay);
        assert!(hyb.raster_coverage_ratio > 0.9);

        // 3. Stroked-text detector must NOT short-circuit when scale_ratio is present.
        assert!(is_stroked_text_suspected(false, 1, 1_050));

        // 4. White mask Fill stays TrueColor white (NOT ACI 7); black Stroke & Text remap to ACI 7.
        //    Long line crossing clip rect [20..60, 20..60] mm must be clipped inside the rect.
        let style_stream = format!(
            "1 1 1 rg {:.2} {:.2} {:.2} {:.2} re f\n\
             0 0 0 RG 0.5 w {:.2} {:.2} m {:.2} {:.2} l S\n\
             q {:.2} {:.2} {:.2} {:.2} re W n {:.2} {:.2} m {:.2} {:.2} l S Q\n\
             0 0 0 rg BT /F1 8 Tf {:.2} {:.2} Td (TAG) Tj ET\n",
            mm_to_pt(10.0), mm_to_pt(10.0), mm_to_pt(10.0), mm_to_pt(10.0),
            mm_to_pt(5.0), mm_to_pt(5.0), mm_to_pt(15.0), mm_to_pt(5.0),
            mm_to_pt(20.0), mm_to_pt(20.0), mm_to_pt(40.0), mm_to_pt(40.0),
            mm_to_pt(0.0), mm_to_pt(40.0), mm_to_pt(120.0), mm_to_pt(40.0),
            mm_to_pt(70.0), mm_to_pt(70.0),
        );
        let style_path = dir.path().join("style_clip.pdf");
        std::fs::write(
            &style_path,
            build_minimal_pdf(mm_to_pt(150.0), mm_to_pt(150.0), 0, &style_stream, None, false),
        )
        .unwrap();
        let st = load_single_pdf_page_for_export(
            &style_path,
            1,
            PdfScaleMode::Paper,
            PdfCurveMode::Native,
        )
        .expect("export style/clip PDF");
        assert_eq!(st.doc.header.insertion_units, 0);
        let mut saw_white_fill = false;
        let mut saw_aci7_text = false;
        let mut saw_clipped_line = false;
        for e in st.doc.entities() {
            match e {
                EntityType::Hatch(h) if h.is_solid => {
                    assert_ne!(h.common.color.index(), Some(7), "white mask must not be ACI 7");
                    saw_white_fill = true;
                }
                EntityType::Text(t) if t.value == "TAG" => {
                    assert_eq!(t.common.color.index(), Some(7), "black text must remap to ACI 7");
                    saw_aci7_text = true;
                }
                EntityType::Line(l) if (l.start.y - 40.0).abs() < 0.1 => {
                    assert!((l.start.x - 20.0).abs() < 0.2, "start.x={}", l.start.x);
                    assert!((l.end.x - 60.0).abs() < 0.2, "end.x={}", l.end.x);
                    assert_eq!(l.common.color.index(), Some(7), "black stroke must remap to ACI 7");
                    saw_clipped_line = true;
                }
                _ => {}
            }
        }
        assert!(saw_white_fill && saw_aci7_text && saw_clipped_line);
    }

    #[test]
    fn pr2_compound_solid_hatch_fill_and_stroke_and_bezier_curves() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Plate with inner hole (`f`) -> 1 SOLID HATCH with 2 loops (outer external, hole non-external),
        //    plus FillAndStroke (`B`) -> BOTH a SOLID HATCH and stroked boundary!
        let hatch_stream = format!(
            "0 0 0 rg {:.2} {:.2} {:.2} {:.2} re {:.2} {:.2} {:.2} {:.2} re f*\n\
             0 0 0 rg 1 0 0 RG 0.5 w {:.2} {:.2} {:.2} {:.2} re B\n",
            mm_to_pt(10.0), mm_to_pt(10.0), mm_to_pt(40.0), mm_to_pt(40.0),
            mm_to_pt(20.0), mm_to_pt(20.0), mm_to_pt(20.0), mm_to_pt(20.0),
            mm_to_pt(60.0), mm_to_pt(10.0), mm_to_pt(20.0), mm_to_pt(20.0),
        );
        let h_path = dir.path().join("hatch_hole.pdf");
        std::fs::write(&h_path, build_minimal_pdf(mm_to_pt(120.0), mm_to_pt(80.0), 0, &hatch_stream, None, false)).unwrap();
        let h_out = load_single_pdf_page_for_export(&h_path, 1, PdfScaleMode::Paper, PdfCurveMode::Native)
            .expect("export compound hatch PDF");
        let hatches: Vec<_> = h_out.doc.entities().filter_map(|e| match e {
            EntityType::Hatch(h) if h.is_solid => Some(h),
            _ => None,
        }).collect();
        assert_eq!(hatches.len(), 2, "expected 1 holed hatch + 1 FillAndStroke hatch");
        assert!(hatches.iter().any(|h| h.paths.len() == 2 && h.paths[0].flags.is_external() && !h.paths[1].flags.is_external()));
        assert!(h_out.doc.entities().any(|e| matches!(e, EntityType::LwPolyline(_))), "expected stroke outline from B");

        // 2. Rotated kappa-4 ellipse + general S-curve cubic Bézier in Native vs Biarc mode.
        const K: f64 = 0.552_284_749_830_793_6;
        let rx = mm_to_pt(20.0);
        let ry = mm_to_pt(10.0);
        let cx = mm_to_pt(40.0);
        let cy = mm_to_pt(40.0);
        let curve_stream = format!(
            "0 0 0 RG 0.5 w\n\
             {:.3} {:.3} m {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c \
             {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c \
             {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c \
             {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c h S\n\
             {:.3} {:.3} m {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c S\n",
            cx + rx, cy,
            cx + rx, cy + ry * K, cx + rx * K, cy + ry, cx, cy + ry,
            cx - rx * K, cy + ry, cx - rx, cy + ry * K, cx - rx, cy,
            cx - rx, cy - ry * K, cx - rx * K, cy - ry, cx, cy - ry,
            cx + rx * K, cy - ry, cx + rx, cy - ry * K, cx + rx, cy,
            mm_to_pt(10.0), mm_to_pt(10.0), mm_to_pt(20.0), mm_to_pt(30.0),
            mm_to_pt(35.0), mm_to_pt(-5.0), mm_to_pt(50.0), mm_to_pt(15.0),
        );
        let c_path = dir.path().join("curves.pdf");
        std::fs::write(&c_path, build_minimal_pdf(mm_to_pt(100.0), mm_to_pt(80.0), 0, &curve_stream, None, false)).unwrap();

        let nat = load_single_pdf_page_for_export(&c_path, 1, PdfScaleMode::Paper, PdfCurveMode::Native)
            .expect("export native curves");
        assert!(nat.doc.entities().any(|e| matches!(e, EntityType::Ellipse(el) if (el.minor_axis_ratio - 0.5).abs() < 0.01)));
        assert!(nat.doc.entities().any(|e| matches!(e, EntityType::Spline(sp) if sp.degree == 3 && sp.control_points.len() == 4)));

        let bia = load_single_pdf_page_for_export(&c_path, 1, PdfScaleMode::Paper, PdfCurveMode::Biarc)
            .expect("export biarc curves");
        assert!(bia.doc.entities().any(|e| matches!(e, EntityType::Ellipse(_))));
        assert!(bia.doc.entities().any(|e| matches!(e, EntityType::LwPolyline(p) if p.vertices.iter().any(|v| v.bulge.abs() > 1e-4))));
    }

    #[test]
    fn pr5_tr2_fillstroke_faux_bold_clip_gap_and_shading_fail_closed() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Tr=2 (FillStroke) must emit once, Tr=1 (Stroke-only) must still emit,
        //    double-0 Tr faux-bold (0.08em shift) must dedup while "1100" keeps repeats,
        //    clipped-out text must be dropped, and wide-gap columns must stay split.
        let txt_stream = "\
BT /F1 12 Tf 2 Tr 1 0 0 1 20 180 Tm (Title) Tj ET\n\
BT /F1 12 Tf 1 Tr 1 0 0 1 20 160 Tm (OUTLINE) Tj ET\n\
BT /F1 12 Tf 0 Tr 1 0 0 1 20 140 Tm (BOLD) Tj ET\n\
BT /F1 12 Tf 0 Tr 1 0 0 1 20.8 140 Tm (BOLD) Tj ET\n\
BT /F1 12 Tf 0 Tr 1 0 0 1 20 120 Tm (1100) Tj ET\n\
BT /F1 12 Tf 0 Tr 1 0 0 1 20 100 Tm (L) Tj 1 0 0 1 42 100 Tm (R) Tj ET\n\
q 0 0 120 120 re W n BT /F1 12 Tf 0 Tr 1 0 0 1 150 60 Tm (CLIPPED) Tj ET Q\n\
q 0 0 120 120 re W n BT /F1 12 Tf 0 Tr 1 0 0 1 20 60 Tm (KEPT) Tj ET Q\n";
        let t_path = dir.path().join("pr5_text.pdf");
        std::fs::write(
            &t_path,
            build_minimal_pdf(220.0, 220.0, 0, txt_stream, None, false),
        )
        .unwrap();
        let t_out = load_single_pdf_page_for_export(
            &t_path,
            1,
            PdfScaleMode::Paper,
            PdfCurveMode::Native,
        )
        .expect("export pr5_text");
        let texts: Vec<String> = t_out
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Text(t) => Some(t.value.clone()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|s| s == "Title"), "Tr=2 duplicated/missing: {texts:?}");
        assert!(texts.iter().any(|s| s == "OUTLINE"), "Tr=1 missing: {texts:?}");
        assert_eq!(
            texts.iter().filter(|s| s.as_str() == "BOLD").count(),
            1,
            "double-0 Tr faux-bold must dedup: {texts:?}"
        );
        assert!(texts.iter().any(|s| s == "1100"), "real repeated chars lost: {texts:?}");
        assert!(texts.iter().any(|s| s == "L") && texts.iter().any(|s| s == "R"), "columns merged: {texts:?}");
        assert!(texts.iter().any(|s| s == "KEPT"), "in-clip text dropped: {texts:?}");
        assert!(!texts.iter().any(|s| s.contains("CLIPPED")), "clipped-out text leaked: {texts:?}");

        // 2. Axial `/ShadingType 2` (`sh`) converts to a true LINEAR gradient HATCH (never ACI 7 black),
        //    while non-radial/axial mesh shadings (`/ShadingType 6` Coons patch) still fail closed.
        let mut sh_pdf = Vec::<u8>::new();
        let sh_stream = "q 10 10 40 40 re W n /Sh0 sh Q\n";
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /Shading << /Sh0 5 0 R >> >> /Contents 4 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{sh_stream}\nendstream", sh_stream.len()),
            "<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 100 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >>".to_string(),
        ];
        use std::io::Write as _;
        sh_pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut offs = vec![0usize];
        for (i, body) in objs.iter().enumerate() {
            offs.push(sh_pdf.len());
            let _ = writeln!(sh_pdf, "{} 0 obj\n{body}\nendobj", i + 1);
        }
        let xp = sh_pdf.len();
        let _ = writeln!(sh_pdf, "xref\n0 {}", objs.len() + 1);
        let _ = writeln!(sh_pdf, "0000000000 65535 f ");
        for off in offs.iter().skip(1) {
            let _ = writeln!(sh_pdf, "{off:010} 00000 n ");
        }
        let _ = writeln!(
            sh_pdf,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xp}\n%%EOF",
            objs.len() + 1
        );
        let sh_path = dir.path().join("pr5_shading.pdf");
        std::fs::write(&sh_path, sh_pdf).unwrap();
        let sh_out = load_single_pdf_page_for_export(
            &sh_path,
            1,
            PdfScaleMode::Paper,
            PdfCurveMode::Native,
        )
        .expect("export pr5_shading");
        let grad_hatches: Vec<_> = sh_out
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Hatch(h) => Some(h),
                _ => None,
            })
            .collect();
        assert_eq!(grad_hatches.len(), 1, "expected 1 native gradient HATCH");
        assert!(grad_hatches[0].gradient_color.enabled);
        assert_eq!(grad_hatches[0].gradient_color.name, "LINEAR");
        assert_eq!(sh_out.unsupported_shadings, 0);

        let mut mesh_pdf = Vec::<u8>::new();
        let mesh_objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /Shading << /Sh0 5 0 R >> >> /Contents 4 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{sh_stream}\nendstream", sh_stream.len()),
            "<< /ShadingType 6 /ColorSpace /DeviceRGB /BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 /Decode [0 100 0 100 0 1 0 1 0 1] /Length 0 >>\nstream\n\nendstream".to_string(),
        ];
        mesh_pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut moffs = vec![0usize];
        for (i, body) in mesh_objs.iter().enumerate() {
            moffs.push(mesh_pdf.len());
            let _ = writeln!(mesh_pdf, "{} 0 obj\n{body}\nendobj", i + 1);
        }
        let mxp = mesh_pdf.len();
        let _ = writeln!(mesh_pdf, "xref\n0 {}", mesh_objs.len() + 1);
        let _ = writeln!(mesh_pdf, "0000000000 65535 f ");
        for off in moffs.iter().skip(1) {
            let _ = writeln!(mesh_pdf, "{off:010} 00000 n ");
        }
        let _ = writeln!(
            mesh_pdf,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{mxp}\n%%EOF",
            mesh_objs.len() + 1
        );
        let mesh_path = dir.path().join("pr5_mesh_shading.pdf");
        std::fs::write(&mesh_path, mesh_pdf).unwrap();
        let mesh_out = load_single_pdf_page_for_export(
            &mesh_path,
            1,
            PdfScaleMode::Paper,
            PdfCurveMode::Native,
        )
        .expect("export pr5_mesh_shading");
        let mesh_hatches = mesh_out
            .doc
            .entities()
            .filter(|e| matches!(e, EntityType::Hatch(_)))
            .count();
        assert_eq!(mesh_hatches, 0, "mesh shading must not become fake ACI 7 black HATCH");
        assert!(mesh_out.unsupported_shadings >= 1, "expected unsupported_shadings >= 1");
    }

    #[test]
    fn pr6_micro_scale_text_preserves_true_height_and_width_factor_fits_pdf_span() {
        let dir = tempfile::tempdir().unwrap();

        // 1. AutoCAD-style `0.03 0 0 0.03 0 0 cm` scaling: 0.25 pt * 0.03 = 0.0075 pt (~0.0026 mm).
        //    Must NOT be inflated to 0.1 / 0.05 mm, and separate labels 0.05 pt*0.03? No: 2 pt*0.03 = 0.021 mm
        //    apart (~8x true height) must stay separate instead of fusing into one giant string.
        let micro_stream = "\
0.03 0 0 0.03 0 0 cm\n\
BT /F1 0.25 Tf 0 Tr 1 0 0 1 100 100 Tm (A) Tj 1 0 0 1 102 100 Tm (B) Tj ET\n";
        let m_path = dir.path().join("pr6_micro.pdf");
        std::fs::write(&m_path, build_minimal_pdf(595.0, 842.0, 0, micro_stream, None, false)).unwrap();
        let m_out = load_single_pdf_page_for_export(
            &m_path,
            1,
            PdfScaleMode::Paper,
            PdfCurveMode::Native,
        )
        .expect("export micro pdf");
        let texts: Vec<_> = m_out
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Text(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 2, "micro labels must stay split: {:?}", texts.iter().map(|t| &t.value).collect::<Vec<_>>());
        for t in &texts {
            assert!(
                t.height < 0.01,
                "micro text height inflated to {} (expected < 0.01 mm)",
                t.height
            );
        }

        // 2. Horizontally condensed text (`0.65` X scale via Tm) must write fitted width_factor < 0.9.
        let cond_stream = "BT /F1 12 Tf 0 Tr 0.65 0 0 1 20 100 Tm (CONDENSED) Tj ET\n";
        let c_path = dir.path().join("pr6_cond.pdf");
        std::fs::write(&c_path, build_minimal_pdf(200.0, 200.0, 0, cond_stream, None, false)).unwrap();
        let c_out = load_single_pdf_page_for_export(
            &c_path,
            1,
            PdfScaleMode::Paper,
            PdfCurveMode::Native,
        )
        .expect("export condensed pdf");
        let cond = c_out
            .doc
            .entities()
            .find_map(|e| match e {
                EntityType::Text(t) if t.value == "CONDENSED" => Some(t),
                _ => None,
            })
            .expect("condensed text present");
        assert!(
            cond.width_factor < 0.90 && cond.width_factor >= 0.25,
            "expected condensed width_factor in [0.25, 0.90), got {}",
            cond.width_factor
        );
    }

    #[test]
    fn pr7_sidecar_raster_images_attach_with_imagedef_and_reactor() {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("with_img.pdf");
        let stream = "q 40 0 0 20 10 10 cm /Im0 Do Q\n0 0 0 RG 0.5 w 10 10 40 20 re S\n";
        std::fs::write(&pdf_path, build_minimal_pdf(100.0, 100.0, 0, stream, None, true)).unwrap();

        let mut out = load_single_pdf_page_for_export_with_mode(
            &pdf_path,
            1,
            PdfScaleMode::Paper,
            PdfCurveMode::Native,
            PdfMaterialization { capture_images: true, ..Default::default() },
        )
        .expect("export pdf with image capture");
        assert_eq!(out.images.len(), 1, "expected 1 captured raster image");

        let dxf_out = dir.path().join("exported.dxf");
        let report = crate::pdf_images::write_sidecar_images_and_attach(
            &mut out.doc,
            &out.images,
            &out.entity_stream_order,
            &dxf_out,
            out.coord_scale,
        )
        .expect("attach sidecar image");
        assert_eq!(report.exported_images, 1);
        assert_eq!(report.unique_files, 1);
        assert_eq!(report.skipped_images, 0);
        let sidecar = dir.path().join("exported_images");
        assert!(sidecar.is_dir(), "sidecar dir missing");
        let pngs: Vec<_> = std::fs::read_dir(&sidecar).unwrap().flatten().collect();
        assert_eq!(pngs.len(), 1, "expected 1 sidecar PNG");

        let img_ent = out
            .doc
            .entities()
            .find_map(|e| match e {
                EntityType::RasterImage(ri) => Some(ri),
                _ => None,
            })
            .expect("RasterImage entity missing");
        let def_h = img_ent.definition_handle.expect("definition_handle missing");
        let reactor_h = img_ent
            .definition_reactor_handle
            .expect("reactor_handle missing");
        match out.doc.objects.get(&def_h) {
            Some(acadrust::objects::ObjectType::ImageDefinition(def)) => {
                assert!(def.file_name.starts_with("exported_images/img_"));
                assert!(def.reactors.contains(&reactor_h));
            }
            other => panic!("expected ImageDefinition, got {other:?}"),
        }
        assert!(matches!(
            out.doc.objects.get(&reactor_h),
            Some(acadrust::objects::ObjectType::ImageDefinitionReactor(_))
        ));
    }

    #[test]
    fn pr8_zero_length_strokes_obey_iso32000_line_cap_and_dedup() {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("iso_dots.pdf");
        // 1) Butt cap (0 J) & square cap (2 J) zero-length strokes -> no output.
        // 2) Round cap (1 J) with 0 w -> no output.
        // 3) Round cap (1 J) with 4 w repeated twice -> deduplicated into 1 DONUT LwPolyline.
        // 4) Micro-scale `0.03 cm` round cap with 24 w -> exact scaled DONUT diameter.
        // 5) Real non-zero stroke -> preserved as LINE.
        let stream = "\
0 J 4 w 10 10 m 10 10 l S\n\
2 J 4 w 20 10 m 20 10 l S\n\
1 J 0 w 30 10 m 30 10 l S\n\
1 J 4 w 40 10 m 40 10 l S\n\
1 J 4 w 40 10 m 40 10 l S\n\
0 J 1 w 50 10 m 55 10 l S\n\
0 J 1 w 55 10 m 50 10 l S\n\
1 1 1 rg 180 180 5 5 re f\n\
0 J 1 w 50 10 m 55 10 l S\n\
1 1 1 rg 45 5 15 15 re f\n\
0 J 1 w 50 10 m 55 10 l S\n\
q 0.03 0 0 0.03 0 0 cm 1 J 24 w 1000 1000 m 1000 1000 l S Q\n";
        std::fs::write(
            &pdf_path,
            build_minimal_pdf(200.0, 200.0, 0, stream, None, false),
        )
        .unwrap();

        let out = load_single_pdf_page_for_export(
            &pdf_path,
            1,
            PdfScaleMode::Paper,
            PdfCurveMode::Native,
        )
        .expect("export iso_dots.pdf");

        let mut lines = 0usize;
        let mut donuts: Vec<(f64, bool, usize)> = Vec::new();
        for e in out.doc.entities() {
            match e {
                EntityType::Line(_) => lines += 1,
                EntityType::LwPolyline(p) => {
                    assert!(
                        p.vertices.iter().all(|v| (v.bulge - 1.0).abs() < 1e-12),
                        "expected DONUT bulge == 1.0"
                    );
                    donuts.push((p.constant_width, p.is_closed, p.vertices.len()));
                }
                _ => {}
            }
        }
        assert_eq!(lines, 2, "reversed dup collapses, line after opaque fill stays");
        assert_eq!(donuts.len(), 2, "expected 2 deduped DONUT dots, got {donuts:?}");
        for &(cw, closed, vlen) in &donuts {
            assert!(closed && vlen == 2, "expected closed 2-vertex DONUT");
            assert!(cw > 0.0);
        }
        let mut widths: Vec<f64> = donuts.iter().map(|d| d.0).collect();
        widths.sort_by(f64::total_cmp);
        let expect_micro = 24.0 * 0.03 * PT_TO_MM * 0.5;
        let expect_four = 4.0 * PT_TO_MM * 0.5;
        assert!((widths[0] - expect_micro).abs() < 1e-6, "got {}, want {expect_micro}", widths[0]);
        assert!((widths[1] - expect_four).abs() < 1e-6, "got {}, want {expect_four}", widths[1]);
    }

    #[test]
    fn pdf_extgstate_and_transparency_group_alpha_propagate_to_cad_entities() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pdf_path = dir.path().join("alpha_watermark.pdf");
        let form_stream = "0 0 0 rg BT /F1 12 Tf 20 80 Td (GROUP) Tj ET";
        let page_stream = "\
q /GS20 gs 0 0 0 rg 0 0 0 RG BT /F1 24 Tf 10 20 Td (DRAFT) Tj ET 10 10 m 80 10 l S Q\n\
q /GS50 gs /Fm1 Do Q\n\
q /GS0 gs 0 0 0 rg 0 0 0 RG BT /F1 12 Tf 10 120 Td (HIDDEN_VIS) Tj ET 10 110 m 80 110 l S 3 Tr BT /F1 12 Tf 10 140 Td (SHX_3TR) Tj ET Q\n\
q 0 0 0 rg BT /F1 12 Tf 10 160 Td (OPAQUE) Tj ET Q\n";
        let objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 4 0 R >> /ExtGState << /GS20 6 0 R /GS50 7 0 R /GS0 8 0 R >> /XObject << /Fm1 9 0 R >> >> /Contents 5 0 R >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            format!("<< /Length {} >>\nstream\n{page_stream}\nendstream", page_stream.len()),
            "<< /Type /ExtGState /ca 0.2 /CA 0.2 >>".to_string(),
            "<< /Type /ExtGState /ca 0.5 /CA 0.5 >>".to_string(),
            "<< /Type /ExtGState /ca 0.0 /CA 0.0 >>".to_string(),
            format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 200 200] /Group << /Type /Group /S /Transparency /I true >> /Resources << /Font << /F1 4 0 R >> >> /Length {} >>\nstream\n{form_stream}\nendstream",
                form_stream.len()
            ),
        ];
        let mut pdf = Vec::from(&b"%PDF-1.4\n"[..]);
        let mut offsets = vec![0usize];
        for (i, body) in objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref_pos = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for off in offsets.iter().skip(1) {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n", objs.len() + 1).as_bytes(),
        );
        std::fs::write(&pdf_path, pdf).expect("write pdf");

        let out = load_single_pdf_page_for_export(
            &pdf_path,
            1,
            PdfScaleMode::Paper,
            PdfCurveMode::Native,
        )
        .expect("export alpha_watermark.pdf");

        let mut texts = std::collections::HashMap::new();
        let mut line_tr = Vec::new();
        for e in out.doc.entities() {
            match e {
                EntityType::Text(t) => {
                    texts.insert(t.value.clone(), t.common.transparency);
                }
                EntityType::Line(l) => {
                    line_tr.push(l.common.transparency);
                }
                _ => {}
            }
        }
        assert_eq!(texts.get("DRAFT"), Some(&acadrust::types::Transparency::Explicit(204)));
        assert_eq!(texts.get("GROUP"), Some(&acadrust::types::Transparency::Explicit(127)));
        assert_eq!(texts.get("OPAQUE"), Some(&acadrust::types::Transparency::ByLayer));
        assert!(!texts.contains_key("HIDDEN_VIS"), "visible alpha=0 text must be dropped");
        assert_eq!(texts.get("SHX_3TR"), Some(&acadrust::types::Transparency::ByLayer), "3 Tr searchable text must survive");
        assert_eq!(line_tr, vec![acadrust::types::Transparency::Explicit(204)], "alpha=0 line dropped, /CA 0.2 kept");
    }

    fn mapped_text_pdf(stream: &str) -> Vec<u8> {
        // Helvetica has no embedded Unicode cmap. Printable input bytes must
        // not be mistaken for ASCII when a ToUnicode entry is corrupt.
        let bytes = build_minimal_pdf(300., 200., 0, stream, None, false);
        let mut pdf = lopdf::Document::load_mem(&bytes).unwrap();
        let cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap
            /CMapName /Test def /CMapType 2 def
            1 begincodespacerange <00> <FF> endcodespacerange
            6 beginbfchar
            <41> <FFFD>
            <42> <E123>
            <43> <00660069>
            <44> <4E91>
            <45> <005A>
            <46> <0041FFFD>
            endbfchar
            endcmap CMapName currentdict /CMap defineresource pop end end";
        let map = pdf.add_object(lopdf::Stream::new(lopdf::Dictionary::new(), cmap.to_vec()));
        pdf.get_dictionary_mut((4, 0))
            .unwrap()
            .set("ToUnicode", map);
        let mut out = Vec::new();
        pdf.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn pdf_unicode_preserves_ligatures_and_skips_unrecoverable_mappings() {
        let pdf = mapped_text_pdf("BT /F1 14 Tf 20 60 Td (ABCDEF) Tj ET");
        let page = export_page(pdf, 1);
        let text: String = page
            .doc
            .entities()
            .filter_map(|entity| match entity {
                EntityType::Text(t) => Some(t.value.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "fi云Z");
        assert_eq!(page.skipped_unmapped_glyphs, 3);
    }

    #[test]
    fn pdf_unicode_skipped_glyphs_are_unmaterialized_unless_clipped_out() {
        let stream = "BT /F1 14 Tf 20 60 Td (AB) Tj ET";
        let page = export_page(mapped_text_pdf(stream), 1);
        assert_eq!(page.page_content, PdfPageContent::Unmaterialized);
        assert_eq!(page.skipped_unmapped_glyphs, 2);
        let clipped = export_page(mapped_text_pdf(&format!("0 0 1 1 re W n {stream}")), 1);
        assert_eq!(clipped.page_content, PdfPageContent::Blank);
        assert_eq!(clipped.skipped_unmapped_glyphs, 0);
    }

    #[cfg(feature = "agent-compiler")]
    #[test]
    fn pdf_unicode_reports_unmapped_text_instead_of_writing_a_blank_drawing() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("unmapped.pdf");
        std::fs::write(&pdf, mapped_text_pdf("BT /F1 14 Tf 20 60 Td (AB) Tj ET")).unwrap();
        let err = import_err(
            &pdf,
            &dir.path().join("unmapped.dxf"),
            Some(serde_json::json!({"allowEmptyPage": true})),
        );
        assert_eq!(err["code"], "PDF_CONTENT_UNMATERIALIZED");
        assert_eq!(err["detail"]["skipped_unmapped_glyphs"], 2);
    }

    #[test]
    fn pdf_unicode_decodes_pdfdocencoding_layers_and_marked_unicode_strings() {
        let page = export_page(
            build_minimal_pdf(
                300.,
                200.,
                0,
                "/OC /L1 BDC 20 20 m 40 40 l S EMC",
                Some(r"Caf\351-\240"),
                false,
            ),
            1,
        );
        assert!(page.doc.entities().any(|e| e.common().layer == "Café-€"));
        assert_eq!(
            decode_pdf_text_bytes(b"\xFE\xFF\x4E\x91").as_deref(),
            Some("云")
        );
        assert_eq!(
            decode_pdf_text_bytes(b"\xEF\xBB\xBF\xE4\xBA\x91").as_deref(),
            Some("云")
        );
    }

    #[test]
    fn pdf_unicode_recovers_bomless_utf8_layer_names() {
        let page = export_page(
            build_minimal_pdf(
                300.,
                200.,
                0,
                "/OC /L1 BDC 20 20 m 40 40 l S EMC",
                Some(r"\344\272\221"),
                false,
            ),
            1,
        );
        assert!(page.doc.entities().any(|e| e.common().layer == "云"));
        assert_eq!(decode_pdf_text_bytes(b"mm").as_deref(), Some("mm"));
        assert_eq!(decode_pdf_text_bytes(b"Caf\xE9").as_deref(), Some("Café"));
    }

    #[test]
    fn pdf_ocg_layer_names_pass_spec_audit_symbol_rules_1566() {
        let audit_symbol_findings = |doc: &CadDocument| -> Vec<String> {
            crate::writeback::spec_audit::audit_dxf_spec(doc)
                .findings
                .into_iter()
                .filter(|f| f.code.starts_with("symbol_name"))
                .map(|f| f.message)
                .collect()
        };
        let stream = "/OC /L1 BDC 20 20 m 40 40 l S 60 60 m 80 20 l S EMC";
        // The comma is replaced, the apostrophe is a legal extended-name
        // character and stays, and a name made only of illegal characters
        // gets its own `PDF-OCG` layer instead of joining unlayered layer 0.
        let cases = [
            ("A,B", "A_B"),
            ("Owner's", "Owner's"),
            ("Owner's,plan", "Owner's_plan"),
            ("A-WALL 2", "A-WALL 2"),
            (",=", "PDF-OCG"),
            ("0", "0_2"),
        ];
        for (ocg, want) in cases {
            let page = export_page(build_minimal_pdf(300., 200., 0, stream, Some(ocg), false), 1);
            let layers: Vec<_> =
                page.doc.entities().map(|e| e.common().layer.clone()).collect();
            assert!(!layers.is_empty(), "ocg={ocg:?}");
            assert!(layers.iter().all(|l| l == want), "ocg={ocg:?} layers={layers:?}");
            assert!(page.doc.layers.iter().any(|l| l.name == want), "ocg={ocg:?}");
            assert_eq!(audit_symbol_findings(&page.doc), Vec::<String>::new(), "ocg={ocg:?}");
        }
    }

    #[test]
    fn sanitize_layer_name_matches_spec_audit_charset_and_utf16_limit_1566() {
        use crate::writeback::spec_audit::{ILLEGAL_SYMBOL_CHARS, SYMBOL_LEN_EXTNAMES};
        for c in ILLEGAL_SYMBOL_CHARS.chars().chain(['\t', '\u{7f}']) {
            let got = sanitize_layer_name(&format!("A{c}B"));
            assert_eq!(got.as_deref(), Some("A_B"), "char {c:?}");
            assert!(crate::drawing::valid_name(got.as_deref().unwrap()), "char {c:?}");
        }
        // Legal extended-name characters stay intact, the apostrophe included.
        let keep = ["Owner's", "'", "云 墙-1", "A-WALL 2", "$PLAN_01", "Café-€", "#1 (B)", "a.b+c~d"];
        for keep in keep {
            assert_eq!(sanitize_layer_name(keep).as_deref(), Some(keep));
        }
        // Spaces exposed by stripping replaced characters are trimmed too, so
        // the layer never starts with whitespace.
        assert_eq!(sanitize_layer_name("; A ;").as_deref(), Some("A"));
        assert_eq!(sanitize_layer_name("_\t_B C_").as_deref(), Some("B C"));
        for gone in ["", "   ", ",=", "\u{1}\u{7f}", "_,_", "; ;"] {
            assert_eq!(sanitize_layer_name(gone), None, "{gone:?}");
        }
        let ascii = sanitize_layer_name(&"a".repeat(SYMBOL_LEN_EXTNAMES + 45)).unwrap();
        assert_eq!(ascii.encode_utf16().count(), SYMBOL_LEN_EXTNAMES);
        let exact = "云".repeat(SYMBOL_LEN_EXTNAMES);
        assert_eq!(sanitize_layer_name(&exact).as_deref(), Some(exact.as_str()));
        // Astral characters count as two code units and are never split.
        let astral = sanitize_layer_name(&"\u{1F600}".repeat(200)).unwrap();
        assert_eq!(astral.encode_utf16().count(), SYMBOL_LEN_EXTNAMES - 1);
        assert!(crate::drawing::valid_name(&astral));
        // The old cap was 128 chars; names between 128 and 255 units survive whole.
        let mid = "b".repeat(200);
        assert_eq!(sanitize_layer_name(&mid).as_deref(), Some(mid.as_str()));
        // Truncation never leaves trailing whitespace the audit would reject.
        let spaced = format!("{} x", "a".repeat(SYMBOL_LEN_EXTNAMES - 1));
        let got = sanitize_layer_name(&spaced).unwrap();
        assert_eq!(got, "a".repeat(SYMBOL_LEN_EXTNAMES - 1));
        assert!(crate::drawing::valid_name(&got));
    }

    #[test]
    fn pdf_layer_names_keep_distinct_ocgs_apart_after_sanitizing_1581() {
        use crate::writeback::spec_audit::SYMBOL_LEN_EXTNAMES;
        let mut names = PdfLayerNames::default();
        let mut resolve = |name: &str| names.resolve(&format!("{OCG_KEY_PREFIX}{name}"));
        // Sanitizing folds these onto one name; each OCG keeps its own layer,
        // and a key seen again maps to the layer it got first.
        for (name, want) in [
            ("A,B", "A_B"),
            ("A;B", "A_B_2"),
            ("A_B", "A_B_3"),
            ("A,B", "A_B"),
            ("A_B", "A_B_3"),
            // The layer table ignores case the way acadrust compares names.
            ("Wall", "Wall"),
            ("WALL", "WALL_2"),
            ("wall", "wall_3"),
            ("ölçü", "ölçü"),
            ("ÖLÇÜ", "ÖLÇÜ_2"),
            // Dotless i is not I, so these are two layers without a suffix.
            ("YAZI", "YAZI"),
            ("Yazı", "Yazı"),
            // A suffixed name never collides with a later literal one.
            ("A_B_2", "A_B_2_2"),
            // Layer 0 belongs to unlayered content alone: an OCG named 0 and
            // every OCG whose name has nothing legal in it get layers of their
            // own, deterministic in the order they are met.
            ("0", "0_2"),
            (",=", "PDF-OCG"),
            (";;", "PDF-OCG_2"),
            ("", "PDF-OCG_3"),
            ("\u{0}", "PDF-OCG_4"),
            ("\u{1}", "PDF-OCG_5"),
            ("0", "0_2"),
            (",=", "PDF-OCG"),
            // A literal name still never collides with an earlier suffixed one.
            ("PDF-OCG", "PDF-OCG_6"),
            ("pdf-ocg_2", "pdf-ocg_2_2"),
            // A NUL inside a name is not the dimension marker.
            ("A\u{0}", "A"),
            ("A\u{1}", "A_2"),
        ] {
            assert_eq!(resolve(name), want, "name={name:?}");
            assert!(crate::drawing::valid_name(want), "{want:?}");
        }
        // A suffix on a full-length name still fits the UTF-16 limit.
        let long = "a".repeat(SYMBOL_LEN_EXTNAMES);
        assert_eq!(resolve(long.as_str()), long);
        let twin = resolve(format!("{long},").as_str());
        assert_eq!(twin, format!("{}_2", "a".repeat(SYMBOL_LEN_EXTNAMES - 2)));
        assert_eq!(twin.encode_utf16().count(), SYMBOL_LEN_EXTNAMES);
        assert!(crate::drawing::valid_name(&twin));
        let astral = "\u{1F600}".repeat(127);
        assert_eq!(resolve(astral.as_str()), astral);
        let astral_twin = resolve(format!("{astral},").as_str());
        assert_eq!(astral_twin, format!("{}_2", "\u{1F600}".repeat(126)));
        assert!(astral_twin.encode_utf16().count() <= SYMBOL_LEN_EXTNAMES);
        // Unlayered content, the one key without the OCG prefix, keeps layer 0.
        drop(resolve);
        assert_eq!(names.resolve("0"), "0");
    }

    #[test]
    fn pdf_ocgs_with_colliding_sanitized_names_import_as_separate_layers_1581() {
        let audit_symbol_findings = |doc: &CadDocument| -> Vec<String> {
            crate::writeback::spec_audit::audit_dxf_spec(doc)
                .findings
                .into_iter()
                .filter(|f| f.code.starts_with("symbol_name"))
                .map(|f| f.message)
                .collect()
        };
        // Entities per layer, leaving out the overall viewport (ID 1) that
        // `add_layout` puts on layer 0 of every `Page N` layout; the second
        // value counts those viewports so a stray one still fails the test.
        let layer_counts = |doc: &CadDocument| {
            let mut counts = std::collections::BTreeMap::<String, usize>::new();
            let mut overall_viewports = 0usize;
            for e in doc.entities() {
                if matches!(e, EntityType::Viewport(vp) if vp.id == 1 && vp.common.layer == "0") {
                    overall_viewports += 1;
                    continue;
                }
                *counts.entry(e.common().layer.clone()).or_default() += 1;
            }
            (counts, overall_viewports)
        };
        let want = |pairs: &[(&str, usize)]| {
            pairs.iter().map(|(n, c)| ((*n).to_owned(), *c)).collect::<std::collections::BTreeMap<_, _>>()
        };

        // One page through the cad.importPdf path.
        let page = export_page(build_ocg_book_pdf(&[&["A,B", "A_B", "Wall", "WALL"]]), 1);
        assert_eq!(
            layer_counts(&page.doc),
            (want(&[("A_B", 1), ("A_B_2", 1), ("WALL_2", 1), ("Wall", 1)]), 0)
        );
        for name in ["A_B", "A_B_2", "Wall", "WALL_2"] {
            assert!(page.doc.layers.iter().any(|l| l.name == name), "{name}");
        }
        assert_eq!(audit_symbol_findings(&page.doc), Vec::<String>::new());

        // Every page of a book shares one naming: an OCG name keeps its layer
        // on each page, and surrounding spaces are not part of the name.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ocg_book.pdf");
        std::fs::write(
            &path,
            build_ocg_book_pdf(&[&["A,B", "A_B", "Wall"], &["WALL", "A_B", "A;B", " Wall "]]),
        )
        .unwrap();
        let all = load_pdf_as_cad_document_scoped(&path, PdfLoadScope::AllPages).unwrap();
        assert_eq!(
            layer_counts(&all.doc),
            // Page 2 is a paper layout with its own overall viewport.
            (want(&[("A_B", 1), ("A_B_2", 2), ("A_B_3", 1), ("WALL_2", 1), ("Wall", 2)]), 1)
        );
        for name in ["A_B", "A_B_2", "A_B_3", "Wall", "WALL_2"] {
            assert!(all.doc.layers.iter().any(|l| l.name == name), "{name}");
        }
        assert_eq!(audit_symbol_findings(&all.doc), Vec::<String>::new());
    }

    #[test]
    fn pdf_ocgs_named_0_or_unsanitizable_stay_apart_from_unlayered_content_1581() {
        // One unlayered stroke, then one stroke per OCG: `0`, two distinct
        // names with nothing legal in them, and a literal `PDF-OCG`.
        let ocgs = ["0", ",=", ";;", "PDF-OCG"];
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            String::new(),
        ];
        let (mut props, mut stream) = (String::new(), "20 10 m 120 10 l S\n".to_string());
        for (i, name) in ocgs.iter().enumerate() {
            objs.push(format!("<< /Type /OCG /Name ({name}) >>"));
            props.push_str(&format!(" /L{i} {} 0 R", objs.len()));
            let y = 30 + 10 * i;
            stream.push_str(&format!("/OC /L{i} BDC 20 {y} m 120 {y} l S EMC\n"));
        }
        objs[2] = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Properties <<{props} >> >> /Contents {} 0 R >>",
            objs.len() + 1
        );
        objs.push(format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()));
        let page = export_page(pdf_from_objects(&objs), 1);
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        for e in page.doc.entities() {
            *counts.entry(e.common().layer.clone()).or_default() += 1;
        }
        let want: std::collections::BTreeMap<String, usize> =
            [("0", 1), ("0_2", 1), ("PDF-OCG", 1), ("PDF-OCG_2", 1), ("PDF-OCG_3", 1)]
                .into_iter()
                .map(|(n, c)| (n.to_owned(), c))
                .collect();
        assert_eq!(counts, want);
        for name in ["0_2", "PDF-OCG", "PDF-OCG_2", "PDF-OCG_3"] {
            assert!(page.doc.layers.iter().any(|l| l.name == name), "{name}");
        }
        let findings: Vec<_> = crate::writeback::spec_audit::audit_dxf_spec(&page.doc)
            .findings
            .into_iter()
            .filter(|f| f.code.starts_with("symbol_name"))
            .map(|f| f.message)
            .collect();
        assert_eq!(findings, Vec::<String>::new());
    }

    #[test]
    fn pdf_unicode_preserves_text_around_isolated_utf16_surrogates() {
        let name = b"\xFE\xFF\x00A\xD8\x00\x00B\xDC\x00\x00C";
        assert_eq!(decode_pdf_text_bytes(name).as_deref(), Some("A\u{FFFD}B\u{FFFD}C"));
    }

    #[test]
    fn build_gid_to_unicode_map_handles_valid_symbol_and_invalid_fonts() {
        // Minimal sfnt with a single Windows Unicode BMP cmap format-4 table mapping:
        // 'E' (0x0045) -> GID 0x0028, 'P' (0x0050) -> GID 0x0033, '云' (0x4E91) -> GID 0x04C1.
        let build_sfnt = |enc_id: u16| -> Vec<u8> {
            let starts: [u16; 4] = [0x0045, 0x0050, 0x4E91, 0xFFFF];
            let ends: [u16; 4] = [0x0045, 0x0050, 0x4E91, 0xFFFF];
            let deltas: [i16; 4] = [
                (0x0028i32 - 0x0045i32) as i16,
                (0x0033i32 - 0x0050i32) as i16,
                (0x04C1i32 - 0x4E91i32) as i16,
                1,
            ];
            let mut f4 = Vec::new();
            let seg_count = starts.len() as u16;
            let len = 16 + seg_count * 8;
            for v in [4u16, len, 0, seg_count * 2, 8, 2, 0] {
                f4.extend_from_slice(&v.to_be_bytes());
            }
            for v in ends { f4.extend_from_slice(&v.to_be_bytes()); }
            f4.extend_from_slice(&0u16.to_be_bytes());
            for v in starts { f4.extend_from_slice(&v.to_be_bytes()); }
            for v in deltas { f4.extend_from_slice(&v.to_be_bytes()); }
            for _ in 0..seg_count { f4.extend_from_slice(&0u16.to_be_bytes()); }

            let mut cmap = Vec::new();
            cmap.extend_from_slice(&0u16.to_be_bytes());
            cmap.extend_from_slice(&1u16.to_be_bytes());
            cmap.extend_from_slice(&3u16.to_be_bytes()); // Windows
            cmap.extend_from_slice(&enc_id.to_be_bytes());
            cmap.extend_from_slice(&12u32.to_be_bytes());
            cmap.extend_from_slice(&f4);

            let mut sfnt = Vec::new();
            sfnt.extend_from_slice(&0x0001_0000u32.to_be_bytes());
            for v in [1u16, 16, 0, 0] { sfnt.extend_from_slice(&v.to_be_bytes()); }
            sfnt.extend_from_slice(b"cmap");
            sfnt.extend_from_slice(&0u32.to_be_bytes());
            sfnt.extend_from_slice(&28u32.to_be_bytes());
            sfnt.extend_from_slice(&(cmap.len() as u32).to_be_bytes());
            sfnt.extend_from_slice(&cmap);
            sfnt
        };
        let unicode_map = build_gid_to_unicode_map(&build_sfnt(1));
        for ch in ['\u{FFFD}', '\u{E000}', '\u{F8FF}', '\u{F0000}', '\u{10FFFD}'] {
            let recovered = glyph_text(Some(BfString::Char(ch)), 0x28, || {
                unicode_map.get(&0x28).copied()
            });
            assert_eq!(recovered.as_deref(), Some("E"));
        }
        assert_eq!(glyph_text(None, 0x28, || None).as_deref(), Some("("));
        assert_eq!(unicode_map.get(&0x0028), Some(&'E'));
        assert_eq!(unicode_map.get(&0x0033), Some(&'P'));
        assert_eq!(unicode_map.get(&0x04C1), Some(&'云'));
        assert!(build_gid_to_unicode_map(&build_sfnt(0)).is_empty(), "symbol cmap must be rejected");
        assert!(build_gid_to_unicode_map(b"not-a-font").is_empty());
    }

    fn standard_fonts(doc: &CadDocument) -> (String, String) {
        let style = doc.text_styles.get("Standard").expect("Standard text style");
        (style.font_file.clone(), style.big_font_file.clone())
    }

    #[test]
    fn restore_pdf_export_standard_fonts_fills_only_empty_fields() {
        // Cleared (PDF-ingest state) -> default SHX + BigFont.
        let mut doc = CadDocument::new();
        if let Some(s) = doc.text_styles.get_mut("Standard") {
            s.font_file.clear();
            s.big_font_file.clear();
        }
        restore_pdf_export_standard_fonts(&mut doc);
        assert_eq!(
            standard_fonts(&doc),
            (PDF_EXPORT_STANDARD_FONT.to_string(), PDF_EXPORT_STANDARD_BIGFONT.to_string())
        );
        // Idempotent.
        restore_pdf_export_standard_fonts(&mut doc);
        assert_eq!(standard_fonts(&doc).0, "simplex.shx");
        assert_eq!(standard_fonts(&doc).1, "gbcbig.shx");

        // Explicit primary font is kept and no BigFont is attached to it.
        let mut doc = CadDocument::new();
        if let Some(s) = doc.text_styles.get_mut("Standard") {
            s.font_file = "NotoSansCJK-Regular.ttc".into();
            s.big_font_file.clear();
        }
        restore_pdf_export_standard_fonts(&mut doc);
        assert_eq!(standard_fonts(&doc), ("NotoSansCJK-Regular.ttc".to_string(), String::new()));

        // Explicit BigFont is kept while the empty primary font gets the default.
        let mut doc = CadDocument::new();
        if let Some(s) = doc.text_styles.get_mut("Standard") {
            s.font_file = "  ".into();
            s.big_font_file = "hztxt.shx".into();
        }
        restore_pdf_export_standard_fonts(&mut doc);
        assert_eq!(standard_fonts(&doc), ("simplex.shx".to_string(), "hztxt.shx".to_string()));
    }

    /// Rings (paper mm) of every solid HATCH on the imported page.
    fn solid_hatch_rings(out: &PdfExportOutcome) -> Vec<Vec<Vec<[f64; 2]>>> {
        out.doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Hatch(h) if h.is_solid => Some(
                    h.paths
                        .iter()
                        .flat_map(|p| p.edges.iter())
                        .filter_map(|edge| match edge {
                            BoundaryEdge::Polyline(pl) => {
                                Some(pl.vertices.iter().map(|v| [v.x, v.y]).collect::<Vec<_>>())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .collect()
    }

    fn crossing_parity(p: [f64; 2], ring: &[[f64; 2]]) -> bool {
        let mut inside = false;
        for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
            if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]) {
                inside = !inside;
            }
        }
        inside
    }

    /// HATCH `Normal` (odd-parity) membership of a point given in PDF points.
    fn hatch_fills_pt(rings_mm: &[Vec<[f64; 2]>], p_pt: [f64; 2]) -> bool {
        let p = [p_pt[0] * PT_TO_MM, p_pt[1] * PT_TO_MM];
        rings_mm.iter().filter(|r| crossing_parity(p, r)).count() % 2 == 1
    }

    /// Exact odd-parity HATCH area in pt² for rings whose source edges sit on whole points:
    /// half-point lattice samples can never lie on such a boundary.
    fn hatch_parity_area_pt2(rings_mm: &[Vec<[f64; 2]>]) -> f64 {
        let pts = rings_mm.iter().flatten();
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for p in pts {
            x0 = x0.min(p[0] / PT_TO_MM);
            y0 = y0.min(p[1] / PT_TO_MM);
            x1 = x1.max(p[0] / PT_TO_MM);
            y1 = y1.max(p[1] / PT_TO_MM);
        }
        let mut hits = 0usize;
        for y in (y0.round() as i64)..(y1.round() as i64) {
            for x in (x0.round() as i64)..(x1.round() as i64) {
                if hatch_fills_pt(rings_mm, [x as f64 + 0.5, y as f64 + 0.5]) {
                    hits += 1;
                }
            }
        }
        hits as f64
    }

    #[test]
    fn curved_fill_and_clip_keep_thin_areas_after_rotation() {
        // Four cubic quadrants, then an implicitly closed arch with x(t) = t,
        // y(t) = 3t(1-t). The arch encloses half the unit square.
        let ellipse = "1 0 m 1 0.55228475 0.55228475 1 0 1 c \
            -0.55228475 1 -1 0.55228475 -1 0 c \
            -1 -0.55228475 -0.55228475 -1 0 -1 c \
            0.55228475 -1 1 -0.55228475 1 0 c h";
        let arch = "0 0 m 0.33333333 1 0.66666667 1 1 0 c";
        for (path, matrix, expected) in [
            (ellipse, "120 0 0 0.12", PI * 120. * 0.12),
            (ellipse, "96 72 -0.072 0.096", PI * 120. * 0.12),
            (ellipse, "30 0 0 30", PI * 900.),
            (arch, "120 0 0 1", 60.),
        ] {
            for paint in ["f", "W n -2 -2 4 4 re f"] {
                let stream = format!("q {matrix} 180 90 cm {path} {paint} Q");
                let out = import_clipped_page(&stream, 0);
                let rings = solid_hatch_rings(&out);
                assert_eq!(rings.len(), 1, "{stream}");
                assert_eq!(rings[0].len(), 1, "{stream}");
                let area = cad_kernel::geom2d::contour_signed_area(&rings[0][0]).abs()
                    / PT_TO_MM.powi(2);
                assert!((area - expected).abs() <= expected * 0.001, "{stream}: {area} vs {expected}");
            }
        }
    }

    #[test]
    fn fill_rule_and_subpath_direction_decide_hatch_region_issue_897() {
        const OUTER: &str = "36 36 216 108 re";
        const SAME: &str = "108 54 72 72 re";
        const REV: &str = "108 54 m 108 126 l 180 126 l 180 54 l h";
        const MIRROR: &str = "-1 0 0 1 360 0 cm";
        // (case, stream, expected HATCH area pt², probe pt, probe filled, ring count if fixed)
        let cases: Vec<(&str, String, f64, [f64; 2], bool, Option<usize>)> = vec![
            ("clip hole, same f", format!("0 0 360 288 re 72 54 18 36 re W* n {OUTER} {SAME} f"),
                22680.0, [144.0, 90.0], true, Some(2)),
            ("clip hole, same f*", format!("0 0 360 288 re 72 54 18 36 re W* n {OUTER} {SAME} f*"),
                17496.0, [144.0, 90.0], false, Some(3)),
            ("same f", format!("{OUTER} {SAME} f"), 23328.0, [144.0, 90.0], true, Some(1)),
            ("same f*", format!("{OUTER} {SAME} f*"), 18144.0, [144.0, 90.0], false, Some(2)),
            ("reverse f", format!("{OUTER} {REV} f"), 18144.0, [144.0, 90.0], false, Some(2)),
            ("reverse f*", format!("{OUTER} {REV} f*"), 18144.0, [144.0, 90.0], false, Some(2)),
            ("single f", format!("{OUTER} f"), 23328.0, [144.0, 90.0], true, Some(1)),
            ("same B", format!("1 w {OUTER} {SAME} B"), 23328.0, [144.0, 90.0], true, Some(1)),
            ("same B*", format!("1 w {OUTER} {SAME} B*"), 18144.0, [144.0, 90.0], false, Some(2)),
            ("mirrored same f", format!("{MIRROR} {OUTER} {SAME} f"), 23328.0, [216.0, 90.0], true, Some(1)),
            ("mirrored reverse f", format!("{MIRROR} {OUTER} {REV} f"), 18144.0, [216.0, 90.0], false, Some(2)),
            ("crossing f", "36 36 144 108 re 108 54 144 72 re f".to_string(), 20736.0, [144.0, 90.0], true, Some(1)),
            ("crossing f*", "36 36 144 108 re 108 54 144 72 re f*".to_string(), 15552.0, [144.0, 90.0], false, None),
            ("disjoint f", "36 36 72 72 re 180 36 m 180 108 l 252 108 l 252 36 l h f".to_string(), 10368.0, [216.0, 72.0], true, Some(2)),
        ];
        let dir = tempfile::tempdir().unwrap();
        for (name, body, want_pt2, probe, want_filled, want_rings) in cases {
            let path = dir.path().join("fill_rule.pdf");
            let stream = format!("0 0 0 rg 0 0 0 RG {body}\n");
            std::fs::write(&path, build_minimal_pdf(360.0, 288.0, 0, &stream, None, false)).unwrap();
            let out = load_single_pdf_page_for_export(&path, 1, PdfScaleMode::Paper, PdfCurveMode::Native)
                .unwrap_or_else(|e| panic!("{name}: import failed: {e:?}"));
            let hatches = solid_hatch_rings(&out);
            assert_eq!(hatches.len(), 1, "{name}: expected one solid HATCH, got {hatches:?}");
            let rings = &hatches[0];
            assert!(want_rings.is_none_or(|n| rings.len() == n), "{name}: rings {rings:?}");
            let area = hatch_parity_area_pt2(rings);
            assert_eq!(area, want_pt2, "{name}: HATCH area {:.2} mm² != {:.2} mm²",
                area * PT_TO_MM * PT_TO_MM, want_pt2 * PT_TO_MM * PT_TO_MM);
            assert_eq!(hatch_fills_pt(rings, probe), want_filled, "{name}: probe {probe:?}");
            // The band between the rings is painted under every rule.
            let band = if name.starts_with("mirrored") { [306.0, 40.0] } else { [54.0, 40.0] };
            assert!(hatch_fills_pt(rings, band), "{name}: band {band:?} must stay filled");
        }
    }

    #[test]
    fn pdf_inspection_keeps_standard_fonts_cleared() {
        let stream = "BT /F1 10 Tf 20 20 Td (NOTE) Tj ET\n";
        let pdf = build_minimal_pdf(200.0, 200.0, 0, stream, None, false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("inspect.pdf");
        std::fs::write(&path, pdf).unwrap();
        let out = load_pdf_as_cad_document_scoped(&path, PdfLoadScope::SinglePage(0)).unwrap();
        // Read-only inspection must keep suppressing bogus `missing_shx_fonts` warnings.
        assert_eq!(standard_fonts(&out.doc), (String::new(), String::new()));
    }

    #[cfg(feature = "agent-compiler")]
    #[test]
    fn import_pdf_to_dxf_restores_standard_shx_and_bigfont() {
        let stream = "BT /F1 10 Tf 20 20 Td (NOTE) Tj ET\n";
        let pdf = build_minimal_pdf(200.0, 200.0, 0, stream, None, false);
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("note.pdf");
        std::fs::write(&pdf_path, pdf).unwrap();
        let out_path = dir.path().join("note.dxf");
        crate::compiler_host::pdf_import::import_pdf_in_process(&pdf_path, &out_path, None)
            .expect("import PDF to DXF");
        let read = acadrust::DxfReader::from_file(&out_path).unwrap().read().unwrap();
        assert_eq!(
            standard_fonts(&read),
            ("simplex.shx".to_string(), "gbcbig.shx".to_string()),
            "PDF-to-DXF export must not leave Standard fonts empty (#850)"
        );
    }

    /// Multi-page PDF with one `(width_pt, height_pt, content)` triple per page, the standard
    /// Helvetica font as `/F1` and, when `with_image`, a 1x1 gray image as `/Im0` (#919).
    pub(crate) fn build_book_pdf(pages: &[(f64, f64, &str)], with_image: bool) -> Vec<u8> {
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            String::new(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\x7f\nendstream".to_string(),
        ];
        let xobj = if with_image { " /XObject << /Im0 4 0 R >>" } else { "" };
        let mut kids = Vec::new();
        for (w, h, stream) in pages {
            let page_id = objs.len() + 1;
            kids.push(format!("{page_id} 0 R"));
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /Font << /F1 3 0 R >>{xobj} >> /Contents {} 0 R >>",
                page_id + 1
            ));
            objs.push(format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()));
        }
        objs[1] = format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len());
        pdf_from_objects(&objs)
    }

    /// Pages whose strokes each sit on their own OCG, named as given.
    fn build_ocg_book_pdf(pages: &[&[&str]]) -> Vec<u8> {
        let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string(), String::new()];
        let mut kids = Vec::new();
        for ocgs in pages {
            let (mut props, mut stream) = (String::new(), String::new());
            for (i, name) in ocgs.iter().enumerate() {
                objs.push(format!("<< /Type /OCG /Name ({name}) >>"));
                props.push_str(&format!(" /L{i} {} 0 R", objs.len()));
                let y = 20 + 10 * i;
                stream.push_str(&format!("/OC /L{i} BDC 20 {y} m 120 {y} l S EMC\n"));
            }
            let page_id = objs.len() + 1;
            kids.push(format!("{page_id} 0 R"));
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Properties <<{props} >> >> /Contents {} 0 R >>",
                page_id + 1
            ));
            objs.push(format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()));
        }
        objs[1] = format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len());
        pdf_from_objects(&objs)
    }

    fn pdf_from_objects(objs: &[String]) -> Vec<u8> {
        let mut buf: Vec<u8> = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets = Vec::new();
        for (idx, body) in objs.iter().enumerate() {
            offsets.push(buf.len());
            let _ = writeln!(buf, "{} 0 obj\n{body}\nendobj", idx + 1);
        }
        let xref_pos = buf.len();
        let _ = writeln!(buf, "xref\n0 {}\n0000000000 65535 f ", objs.len() + 1);
        for off in offsets {
            let _ = writeln!(buf, "{off:010} 00000 n ");
        }
        let _ = writeln!(
            buf,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF",
            objs.len() + 1
        );
        buf
    }

    /// One page whose only paint is a Coons patch mesh (`/ShadingType 6`), which the importer
    /// reports as an unsupported shading and does not materialize.
    pub(crate) fn build_mesh_only_pdf() -> Vec<u8> {
        let stream = "q 10 10 40 40 re W n /Sh0 sh Q\n";
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /Shading << /Sh0 5 0 R >> >> /Contents 4 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
            "<< /ShadingType 6 /ColorSpace /DeviceRGB /BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 /Decode [0 100 0 100 0 1 0 1 0 1] /Length 0 >>\nstream\n\nendstream".to_string(),
        ];
        let mut buf: Vec<u8> = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets = Vec::new();
        for (idx, body) in objs.iter().enumerate() {
            offsets.push(buf.len());
            let _ = writeln!(buf, "{} 0 obj\n{body}\nendobj", idx + 1);
        }
        let xref_pos = buf.len();
        let _ = writeln!(buf, "xref\n0 {}\n0000000000 65535 f ", objs.len() + 1);
        for off in offsets {
            let _ = writeln!(buf, "{off:010} 00000 n ");
        }
        let _ = writeln!(
            buf,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF",
            objs.len() + 1
        );
        buf
    }

    /// The 3 x 3 unit minimum, US Letter and the 14 400 unit (200 in) maximum page size of
    /// ISO 32000-1 Annex C.2.
    const PAGE_SIZES_PT: [(f64, f64); 3] = [(3.0, 3.0), (612.0, 792.0), (14_400.0, 14_400.0)];

    /// Content streams that paint nothing: empty, nested `q`/`Q`, state and transforms only,
    /// an empty text object, nested clips that are never painted, and a path ended with `n`.
    const BLANK_STREAMS: [&str; 7] = [
        "",
        "q Q",
        "q q q q Q Q Q Q",
        "q 1 0 0 1 0 0 cm 0 0 0 rg 0 0 0 RG 2 w Q",
        "BT ET",
        "q 0 0 1 1 re W n q 0 0 1 1 re W n Q Q",
        "0 0 m 1 1 l n",
    ];

    fn export_page(bytes: Vec<u8>, page: usize) -> PdfExportOutcome {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("page.pdf");
        std::fs::write(&path, bytes).unwrap();
        load_single_pdf_page_for_export(&path, page, PdfScaleMode::Paper, PdfCurveMode::Native)
            .unwrap_or_else(|e| panic!("export page {page}: {e:?}"))
    }

    /// Each TEXT by value: insertion point in pt, rotation (radians), DXF 71 bits and the
    /// Middle justification point in pt (`None` when left/baseline justified).
    type TextPose = ([f64; 2], f64, i16, Option<[f64; 2]>);

    fn texts_by_value(out: &PdfExportOutcome) -> HashMap<String, TextPose> {
        out.doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Text(t) => Some((
                    t.value.clone(),
                    (
                        [t.insertion_point.x / PT_TO_MM, t.insertion_point.y / PT_TO_MM],
                        t.rotation,
                        t.generation_flags,
                        (t.horizontal_alignment == TextHorizontalAlignment::Middle)
                            .then(|| t.alignment_point.map(|p| [p.x / PT_TO_MM, p.y / PT_TO_MM]))
                            .flatten(),
                    ),
                )),
                _ => None,
            })
            .collect()
    }

    /// `ink_side` is the sign of the ink's offset from the insertion point along x and y, for
    /// mirrored text; `None` for upright text, which stays left/baseline justified.
    fn assert_text_pose(
        texts: &HashMap<String, TextPose>,
        value: &str,
        at_pt: [f64; 2],
        flags: i16,
        ink_side: Option<[f64; 2]>,
    ) {
        let (at, rotation, got_flags, middle) = texts.get(value).unwrap_or_else(|| panic!("{value} dropped: {texts:?}"));
        assert!((at[0] - at_pt[0]).abs() < 0.05 && (at[1] - at_pt[1]).abs() < 0.05, "{value} at {at:?}");
        // Every case here reads within a quarter turn of upright: no half turn stands in for a mirror.
        assert!(rotation.cos() > 1.0 - 1e-9, "{value} rotated {rotation} rad");
        assert_eq!(*got_flags & 6, flags, "{value} DXF 71");
        match (ink_side, middle) {
            (None, None) => {}
            // Readers that ignore group 71 center the upright glyph box on the Middle point, so it
            // must sit inside the true ink (run center, half a cap height on the up side) and on the page.
            (Some(side), Some(m)) => {
                for k in 0..2 {
                    let off = (m[k] - at[k]) * side[k];
                    assert!(off > 1.0 && off < 60.0, "{value} Middle point {m:?} vs insertion {at:?}");
                    assert!(m[k] > 0.0 && m[k] < 200.0, "{value} Middle point {m:?} off the page");
                }
            }
            other => panic!("{value} justification {other:?}"),
        }
    }

    /// A mirrored text matrix or Form `/Matrix` (`det(CTM * Tm) < 0`) puts the glyph ink on the
    /// right of the baseline: mostly visible labels survive the page clip, labels whose ink is
    /// wholly off the page or `/BBox` stay out, and the survivors keep their mirroring as DXF 71
    /// bits instead of a half turn (#1774).
    #[test]
    fn mirrored_pdf_text_clips_by_its_true_ink_and_keeps_mirror_flags_1774() {
        let page = "q 1 w 10 10 m 190 10 l S Q\n\
BT /F1 12 Tf 1 0 0 -1 50 200.5 Tm (VIS_YMIR) Tj ET\n\
BT /F1 12 Tf 1 0 0 -1 50 -2 Tm (OUT_YMIR) Tj ET\n\
BT /F1 12 Tf -1 0 0 1 150 201 Tm (OUT_XMIR) Tj ET\n\
BT /F1 12 Tf -1 0 0 1 150 100 Tm (VIS_XMIR) Tj ET\n\
BT /F1 12 Tf 1 0 0 1 20 50 Tm (UPRIGHT) Tj ET\n";
        let texts = texts_by_value(&export_page(build_minimal_pdf(200.0, 200.0, 0, page, None, false), 1));
        let mut names: Vec<_> = texts.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["UPRIGHT", "VIS_XMIR", "VIS_YMIR"], "{texts:?}");
        assert_text_pose(&texts, "UPRIGHT", [20.0, 50.0], 0, None);
        assert_text_pose(&texts, "VIS_YMIR", [50.0, 200.5], 4, Some([1.0, -1.0]));
        assert_text_pose(&texts, "VIS_XMIR", [150.0, 100.0], 2, Some([-1.0, 1.0]));

        let form = "BT /F1 12 Tf 1 0 0 1 50 100 Tm (FM_MIR) Tj ET\nBT /F1 12 Tf 1 0 0 1 50 201 Tm (FM_OUT) Tj ET\n";
        let content = "q 1 w 10 10 m 190 10 l S Q\n/Fm1 Do\n";
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [5 0 R] /Count 1 >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 200 200] /Matrix [-1 0 0 1 200 0] /Resources << /Font << /F1 3 0 R >> >> /Length {} >>\nstream\n{form}\nendstream",
                form.len()
            ),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /XObject << /Fm1 4 0 R >> >> /Contents 6 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        let texts = texts_by_value(&export_page(pdf_from_objects(&objs), 1));
        assert_eq!(texts.len(), 1, "FM_OUT ink lies above the page and the /BBox: {texts:?}");
        assert_text_pose(&texts, "FM_MIR", [150.0, 100.0], 2, Some([-1.0, 1.0]));
    }

    /// A near-singular glyph matrix (a vanishing axis, or axes parallel within float noise) reads
    /// as not mirrored, whatever the sign of its determinant; a clear reflection still does.
    #[test]
    fn near_singular_glyph_matrix_is_not_mirrored_1774() {
        let axes = |a: f64, b: f64, c: f64, d: f64| {
            let sx = (a * UNITS_PER_EM_F64).hypot(b * UNITS_PER_EM_F64);
            let sy = (c * UNITS_PER_EM_F64).hypot(d * UNITS_PER_EM_F64);
            is_mirrored_glyph_matrix(a, b, c, d, sx, sy)
        };
        let s = 0.012;
        assert!(axes(s, 0.0, 0.0, -s));
        assert!(axes(-s, 0.0, 0.0, s));
        assert!(!axes(s, 0.0, 0.0, s));
        assert!(!axes(s, 0.0, 0.0, -1e-15), "vanishing up axis");
        assert!(!axes(s, 0.0, 0.0, 0.0), "degenerate up axis");
        // Both axes along +x, their sine a float-noise -1e-12: not a mirror.
        assert!(!axes(s, 0.0, s, -s * 1e-12));
        assert!(!axes(f64::NAN, 0.0, 0.0, -s));
    }

    #[test]
    fn mirrored_text_pose_reads_within_a_quarter_turn_of_upright_1774() {
        assert_eq!(mirrored_text_pose(0.3, false), (0.3, 0));
        assert_eq!(mirrored_text_pose(0.0, true), (0.0, 4));
        let quarter = std::f64::consts::FRAC_PI_2;
        assert_eq!(mirrored_text_pose(quarter, true), (quarter, 4));
        let (rotation, flags) = mirrored_text_pose(PI, true);
        assert_eq!(flags, 2);
        assert!((rotation - TAU).abs() < 1e-12);
        assert_eq!(glyph_up_unit(1.0, 0.0, false), (-0.0, 1.0));
        assert_eq!(glyph_up_unit(1.0, 0.0, true), (0.0, -1.0));
    }

    #[test]
    fn pdf_page_content_classify_covers_every_class_and_extreme_counts() {
        use PdfPageContent::*;
        let max = usize::MAX;
        let cases = [
            ((0, 0, 0, 0, false), Blank),
            ((1, 0, 0, 0, false), Drawing),
            ((0, 1, 0, 0, false), Drawing),
            ((max, max, max, max, true), Drawing),
            ((1, 0, max, max, true), Drawing),
            ((0, 0, 1, 0, false), RasterOnly),
            ((0, 0, max, max, true), RasterOnly),
            ((0, 0, 0, 1, false), Unmaterialized),
            ((0, 0, 0, max, false), Unmaterialized),
            ((0, 0, 0, 0, true), Unmaterialized),
        ];
        for ((v, t, r, u, trunc), want) in cases {
            assert_eq!(PdfPageContent::classify(v, t, r, u, trunc), want, "{:?}", (v, t, r, u, trunc));
        }
        let names: Vec<_> = [Drawing, RasterOnly, Unmaterialized, Blank].map(PdfPageContent::as_str).to_vec();
        assert_eq!(names, ["drawing", "raster_only", "unmaterialized", "blank"]);
    }

    /// `is_raster_only` is derived from the page class alone: exactly one class answers `true`,
    /// whatever the counters behind it, so no caller can re-derive a conflicting verdict.
    #[test]
    fn raster_only_verdict_is_derived_from_the_page_class_alone() {
        use PdfPageContent::*;
        for class in [Drawing, RasterOnly, Unmaterialized, Blank] {
            assert_eq!(class.is_raster_only(), class == RasterOnly, "{class:?}");
        }
        let max = usize::MAX;
        for (v, t, r, u, trunc) in [
            (0, 0, 1, 0, false),
            (0, 0, max, max, true),
            (0, 0, 0, max, true),
            (1, 0, max, 0, false),
            (0, max, max, max, true),
            (0, 0, 0, 0, false),
        ] {
            let class = PdfPageContent::classify(v, t, r, u, trunc);
            let by_counts = v == 0 && t == 0 && r > 0;
            assert_eq!(class.is_raster_only(), by_counts, "{:?}", (v, t, r, u, trunc));
        }
    }

    #[test]
    fn blank_pages_classify_as_blank_at_every_page_scale_and_nesting_depth() {
        for (w, h) in PAGE_SIZES_PT {
            for rotate in [0, 90] {
                for stream in BLANK_STREAMS {
                    let out = export_page(build_minimal_pdf(w, h, rotate, stream, None, false), 1);
                    let what = format!("{w}x{h} pt, rotate {rotate}, stream {stream:?}");
                    assert_eq!(out.page_content, PdfPageContent::Blank, "{what}");
                    assert!(!out.is_raster_only(), "{what}");
                    assert_eq!(out.doc.entities().count(), 0, "{what}");
                    assert_eq!(out.page_1based, 1, "{what}");
                }
            }
        }
    }

    #[test]
    fn painted_pages_are_never_blank_at_any_page_scale() {
        for (w, h) in PAGE_SIZES_PT {
            let line = format!("0 0 0 RG 0.1 w 0 0 m {w} {h} l S");
            let out = export_page(build_minimal_pdf(w, h, 0, &line, None, false), 1);
            assert_eq!(out.page_content, PdfPageContent::Drawing, "{w}x{h} line");
            assert!(out.vector_entities > 0, "{w}x{h} line");

            let nested = format!("q q q {line} Q Q Q");
            let out = export_page(build_minimal_pdf(w, h, 0, &nested, None, false), 1);
            assert_eq!(out.page_content, PdfPageContent::Drawing, "{w}x{h} nested line");

            let text = "BT /F1 0.5 Tf 0 0.2 Td (A) Tj ET";
            let out = export_page(build_minimal_pdf(w, h, 0, text, None, false), 1);
            assert_eq!(out.page_content, PdfPageContent::Drawing, "{w}x{h} text");

            let scan = format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q");
            let out = export_page(build_minimal_pdf(w, h, 0, &scan, None, true), 1);
            assert_eq!(out.page_content, PdfPageContent::RasterOnly, "{w}x{h} scan");
            assert!(out.is_raster_only(), "{w}x{h} scan");
        }
    }

    #[test]
    fn unsupported_paint_only_page_is_unmaterialized_not_blank() {
        let out = export_page(build_mesh_only_pdf(), 1);
        assert_eq!(out.doc.entities().count(), 0);
        assert!(out.unsupported_shadings >= 1);
        assert_eq!(out.page_content, PdfPageContent::Unmaterialized);
        assert!(!out.is_raster_only());
    }

    #[test]
    fn book_pages_keep_their_own_content_class_and_page_number() {
        let pages = [
            (612.0, 792.0, "0 0 0 RG 1 w 72 72 m 540 720 l S"),
            (612.0, 792.0, ""),
            (612.0, 792.0, "BT /F1 12 Tf 72 72 Td (NOTE) Tj ET"),
            (612.0, 792.0, "q Q"),
        ];
        let bytes = build_book_pdf(&pages, false);
        let want = [
            PdfPageContent::Drawing,
            PdfPageContent::Blank,
            PdfPageContent::Drawing,
            PdfPageContent::Blank,
        ];
        for (idx, want) in want.into_iter().enumerate() {
            let out = export_page(bytes.clone(), idx + 1);
            assert_eq!(out.page_content, want, "page {}", idx + 1);
            assert_eq!((out.page_1based, out.page_count), (idx + 1, 4));
        }
    }

    #[cfg(feature = "agent-compiler")]
    fn import_err(pdf: &Path, out: &Path, opts: Option<serde_json::Value>) -> serde_json::Value {
        let opts = opts.map(|v| v.as_object().cloned().unwrap());
        let err = crate::compiler_host::pdf_import::import_pdf_in_process(pdf, out, opts.as_ref())
            .expect_err("import must be refused");
        assert!(!out.exists(), "refused import wrote {}", out.display());
        serde_json::from_str(&err).unwrap_or_else(|_| serde_json::json!({ "raw": err }))
    }

    #[cfg(feature = "agent-compiler")]
    #[test]
    fn import_pdf_refuses_blank_pages_with_their_page_number_and_writes_nothing() {
        use crate::compiler_host::pdf_import::{cad_error_from_host, import_pdf_in_process};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("book.pdf");
        let pages = [
            (612.0, 792.0, "0 0 0 RG 1 w 72 72 m 540 720 l S"),
            (612.0, 792.0, ""),
            (14_400.0, 14_400.0, "q q Q Q"),
            (3.0, 3.0, "0 0 0 RG 0.1 w 0 0 m 3 3 l S"),
        ];
        std::fs::write(&pdf, build_book_pdf(&pages, false)).unwrap();

        for (page, ext) in [(2, "dwg"), (2, "dxf"), (3, "dwg"), (3, "dxf")] {
            let out = dir.path().join(format!("p{page}.{ext}"));
            let err = import_err(&pdf, &out, Some(json!({ "page": page })));
            assert_eq!(err["code"], "EMPTY_DRAWING", "{err}");
            assert_eq!(err["detail"]["page"], page, "{err}");
            assert_eq!(err["detail"]["page_count"], 4, "{err}");
            assert_eq!(err["detail"]["page_content"], "blank", "{err}");
            assert_eq!(err["detail"]["handoff_to_vlm"], false, "{err}");
            let typed = cad_error_from_host(&err.to_string());
            assert_eq!(typed.code(), crate::CadErrorCode::EmptyDrawing, "{typed}");
            // Recover mode with source identity is what the CLI asks for.
            let recover = json!({ "page": page, "mode": "recover", "useSourceIdentity": true });
            assert_eq!(import_err(&pdf, &out, Some(recover))["code"], "EMPTY_DRAWING");
        }

        for page in [1, 4] {
            let out = dir.path().join(format!("p{page}.dwg"));
            let opts = json!({ "page": page }).as_object().cloned().unwrap();
            let ok = import_pdf_in_process(&pdf, &out, Some(&opts)).expect("drawn page imports");
            assert_eq!(ok["page_content"], "drawing", "{ok}");
            assert_eq!(ok["empty_output"], false, "{ok}");
            assert!(out.exists());
        }

        let kept = dir.path().join("kept.dxf");
        let opts = json!({ "page": 2, "allowEmptyPage": true }).as_object().cloned().unwrap();
        let ok = import_pdf_in_process(&pdf, &kept, Some(&opts)).expect("explicit empty page");
        assert_eq!(ok["ok"], true, "{ok}");
        assert_eq!(ok["page"], 2, "{ok}");
        assert_eq!(ok["page_content"], "blank", "{ok}");
        assert_eq!(ok["empty_output"], true, "{ok}");
        let read = acadrust::DxfReader::from_file(&kept).unwrap().read().unwrap();
        assert_eq!(read.entities().count(), 0);

        let bad = json!({ "page": 2, "allowEmptyPage": "yes" });
        let err = import_err(&pdf, &dir.path().join("bad.dwg"), Some(bad));
        assert!(err["raw"].as_str().unwrap_or("").contains("allowEmptyPage must be a boolean"), "{err}");
    }

    /// The success path reads the page class after the decoded document has been moved into the
    /// writer: a scan kept with `allowPartialHybrid` still reports itself as raster-only to the
    /// AI handoff at every page scale and image mode, while a drawn page never does (#919).
    #[cfg(feature = "agent-compiler")]
    #[test]
    fn import_pdf_reports_raster_only_after_writing_kept_scans_at_every_page_scale() {
        use crate::compiler_host::pdf_import::import_pdf_in_process;
        use serde_json::json;
        let raster_tasks = |ok: &serde_json::Value| -> Vec<serde_json::Value> {
            ok["ai_handoff"]["tasks"]
                .as_array()
                .map(|tasks| {
                    tasks.iter().filter(|t| t["kind"] == "trace_raster_underlay").cloned().collect()
                })
                .unwrap_or_default()
        };
        let read_back = |path: &Path| {
            acadrust::DxfReader::from_file(path).unwrap().read().unwrap().entities().count()
        };
        let dir = tempfile::tempdir().unwrap();
        for (idx, (w, h)) in PAGE_SIZES_PT.into_iter().enumerate() {
            let scan_stream = format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q");
            let scan = dir.path().join(format!("scan{idx}.pdf"));
            std::fs::write(&scan, build_book_pdf(&[(w, h, scan_stream.as_str())], true)).unwrap();
            for images in ["sidecar", "skip"] {
                let what = format!("{w}x{h} pt scan, images={images}");
                let out = dir.path().join(format!("scan{idx}-{images}.dxf"));
                let opts = json!({ "allowPartialHybrid": true, "images": images });
                let ok = import_pdf_in_process(&scan, &out, opts.as_object())
                    .unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!(ok["ok"], true, "{what}: {ok}");
                assert_eq!(ok["page_content"], "raster_only", "{what}: {ok}");
                assert_eq!(ok["handoff_to_vlm"], true, "{what}: {ok}");
                let tasks = raster_tasks(&ok);
                assert_eq!(tasks.len(), 1, "{what}: {ok}");
                assert_eq!(tasks[0]["is_raster_only"], true, "{what}: {ok}");
                assert!(out.exists(), "{what}");
                assert_eq!(ok["empty_output"], json!(read_back(&out) == 0), "{what}: {ok}");
            }

            // Control: the same page drawn with a nested stroke is never raster-only.
            let line = format!("q q 0 0 0 RG 0.1 w 0 0 m {w} {h} l S Q Q");
            let drawn = dir.path().join(format!("drawn{idx}.pdf"));
            std::fs::write(&drawn, build_book_pdf(&[(w, h, line.as_str())], false)).unwrap();
            let out = dir.path().join(format!("drawn{idx}.dxf"));
            let opts = json!({ "allowPartialHybrid": true });
            let ok = import_pdf_in_process(&drawn, &out, opts.as_object())
                .unwrap_or_else(|e| panic!("{w}x{h} drawn: {e}"));
            assert_eq!(ok["page_content"], "drawing", "{w}x{h}: {ok}");
            assert_eq!(ok["handoff_to_vlm"], false, "{w}x{h}: {ok}");
            assert!(raster_tasks(&ok).is_empty(), "{w}x{h}: {ok}");
            assert_eq!(ok["empty_output"], false, "{w}x{h}: {ok}");
            assert!(read_back(&out) > 0, "{w}x{h}: {ok}");
        }
    }

    #[cfg(feature = "agent-compiler")]
    #[test]
    fn import_pdf_keeps_unsupported_and_scanned_pages_apart_from_blank_ones() {
        use crate::compiler_host::pdf_import::cad_error_from_host;
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();

        let mesh = dir.path().join("mesh.pdf");
        std::fs::write(&mesh, build_mesh_only_pdf()).unwrap();
        for opts in [None, Some(json!({ "allowEmptyPage": true }))] {
            let err = import_err(&mesh, &dir.path().join("mesh.dwg"), opts);
            assert_eq!(err["code"], "PDF_CONTENT_UNMATERIALIZED", "{err}");
            assert_eq!(err["detail"]["page_content"], "unmaterialized", "{err}");
            assert!(err["detail"]["unsupported_shadings"].as_u64().unwrap_or(0) >= 1, "{err}");
        }

        let scan = dir.path().join("scan.pdf");
        let pages = [(200.0, 200.0, "q 100 0 0 100 10 10 cm /Im0 Do Q")];
        std::fs::write(&scan, build_book_pdf(&pages, true)).unwrap();
        let err = import_err(&scan, &dir.path().join("scan.dwg"), Some(json!({ "allowEmptyPage": true })));
        assert_eq!(err["code"], "RASTER_ONLY_HANDOFF_TO_VLM", "{err}");
        assert_eq!(err["detail"]["page_content"], "raster_only", "{err}");

        // Non-canonical codes keep their previous CLI classification; plain strings are unchanged.
        assert_eq!(cad_error_from_host(&err.to_string()).code(), crate::CadErrorCode::RuntimeError);
        assert_eq!(cad_error_from_host("EmptyFile: x.pdf").code(), crate::CadErrorCode::EmptyDrawing);
        let forged = json!({ "code": "EMPTY_DRAWING", "message": "no canonical prefix" }).to_string();
        assert_eq!(cad_error_from_host(&forged).code(), crate::CadErrorCode::RuntimeError);
    }

    /// One page whose `20 20 100 100` square is filled with coloured tiling pattern `/P1`
    /// (`pattern_dict` and `tile` are its dictionary entries and cell content) inside a black
    /// border, so the page always has paint of its own.
    fn tiling_pattern_pdf(pattern_dict: &str, tile: &str) -> Vec<u8> {
        let page = "q 0 0 0 RG 1 w 0 0 200 200 re S Q\nq /Pattern cs /P1 scn 20 20 100 100 re f Q\n";
        pdf_from_objects(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Pattern << /P1 4 0 R >> >> /Contents 5 0 R >>".to_string(),
            format!(
                "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 {pattern_dict} /Length {} >>\nstream\n{tile}\nendstream",
                tile.len()
            ),
            format!("<< /Length {} >>\nstream\n{page}\nendstream", page.len()),
        ])
    }

    /// `(colour, [(angle, base, dashes)])` of every line-pattern HATCH, in drawing order.
    #[allow(clippy::type_complexity)]
    fn pattern_hatches(out: &PdfExportOutcome) -> Vec<(Color, Vec<(f64, [f64; 2], Vec<f64>)>)> {
        out.doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Hatch(h) if !h.is_solid && !h.gradient_color.enabled => Some((
                    h.common.color,
                    h.pattern
                        .lines
                        .iter()
                        .map(|l| (l.angle, [l.base_point.x, l.base_point.y], l.dash_lengths.clone()))
                        .collect(),
                )),
                _ => None,
            })
            .collect()
    }

    /// Share of the period each dashed family draws, and the circular distances between the
    /// families' dash starts along the x axis, both as fractions of the period.
    fn dash_duty_and_phase_gaps(lines: &[(f64, [f64; 2], Vec<f64>)]) -> (Vec<f64>, Vec<f64>) {
        let period: f64 = lines[0].2.iter().map(|d| d.abs()).sum();
        let duty = lines.iter().map(|l| l.2[0] / period).collect();
        let phases: Vec<f64> = lines.iter().map(|l| (l.1[0] / period).rem_euclid(1.0)).collect();
        let mut gaps = Vec::new();
        for i in 0..phases.len() {
            for j in i + 1..phases.len() {
                let d = (phases[i] - phases[j]).rem_euclid(1.0);
                gaps.push(d.min(1.0 - d));
            }
        }
        gaps.sort_by(f64::total_cmp);
        (duty, gaps)
    }

    fn assert_fractions(got: &[f64], want: &[f64], what: &str) {
        assert_eq!(got.len(), want.len(), "{what}: {got:?} != {want:?}");
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() <= 1e-3, "{what}: {got:?} != {want:?}");
        }
    }

    #[test]
    fn tiling_patterns_keep_dashes_bbox_collinear_dashes_and_each_colour_1776() {
        let cell = "/BBox [0 0 10 10] /XStep 10 /YStep 10";
        let import = |dict: &str, tile: &str| {
            let out = export_page(tiling_pattern_pdf(dict, tile), 1);
            assert_eq!(out.unsupported_patterns, 0, "{tile}");
            pattern_hatches(&out)
        };
        let black = Color::from_rgb(0, 0, 0);
        let red = Color::from_rgb(255, 0, 0);
        let blue = Color::from_rgb(0, 0, 255);

        // `[2 2] 0 d` over a 10 unit period paints 0..2, 4..6 and 8..10 of every tile.
        let hatches = import(cell, "[2 2] 0 d 0 5 m 10 5 l S");
        assert_eq!(hatches.len(), 1, "{hatches:?}");
        let (duty, gaps) = dash_duty_and_phase_gaps(&hatches[0].1);
        assert_fractions(&duty, &[0.2, 0.2, 0.2], "dash duty");
        assert_fractions(&gaps, &[0.2, 0.4, 0.4], "dash starts");

        // `/BBox [0 0 5 10]` cuts the 10 unit line down to its first half.
        let hatches = import("/BBox [0 0 5 10] /XStep 10 /YStep 10", "0 5 m 10 5 l S");
        assert_eq!(hatches.len(), 1, "{hatches:?}");
        let (duty, _) = dash_duty_and_phase_gaps(&hatches[0].1);
        assert_fractions(&duty, &[0.5], "bbox duty");

        // Two dashes on one line, 0..3 and 5..8, are two families half a period apart.
        let hatches = import(cell, "0 5 m 3 5 l S 5 5 m 8 5 l S");
        assert_eq!(hatches.len(), 1, "{hatches:?}");
        let (duty, gaps) = dash_duty_and_phase_gaps(&hatches[0].1);
        assert_fractions(&duty, &[0.3, 0.3], "collinear duty");
        assert_fractions(&gaps, &[0.5], "collinear starts");

        // A diagonal crossing the tile edge is cut by `/BBox` into two dashes on one lattice
        // line that together draw it solid again.
        let hatches = import(cell, "-5 0 m 15 20 l S 5 0 m 25 20 l S");
        assert_eq!(hatches.len(), 1, "{hatches:?}");
        assert_eq!(hatches[0].1.len(), 1, "{hatches:?}");
        assert!(hatches[0].1[0].2.is_empty(), "solid diagonal: {hatches:?}");

        // The same dash painted twice is still one family.
        let hatches = import(cell, "0 5 m 3 5 l S 0 5 m 3 5 l S");
        assert_eq!(hatches[0].1.len(), 1, "{hatches:?}");
        assert_eq!(hatches[0].0, black);

        // An invisible first stroke does not hide the opaque red one after it.
        let hatches = import(
            "/BBox [0 0 10 10] /XStep 10 /YStep 10 /Resources << /ExtGState << /GS0 << /Type /ExtGState /CA 0.0 /ca 0.0 >> /GS1 << /Type /ExtGState /CA 1.0 /ca 1.0 >> >> >>",
            "q /GS0 gs 0 0 1 RG 0 2 m 10 2 l S Q\nq /GS1 gs 1 0 0 RG 0 7 m 10 7 l S Q",
        );
        assert_eq!(hatches.len(), 1, "{hatches:?}");
        assert_eq!(hatches[0].0, red);
        assert_eq!(hatches[0].1.len(), 1);
        assert!(hatches[0].1[0].2.is_empty(), "solid red line: {hatches:?}");

        // A red horizontal and a blue vertical stroke stay two colours.
        let hatches = import(cell, "1 0 0 RG 0 5 m 10 5 l S 0 0 1 RG 5 0 m 5 10 l S");
        assert_eq!(hatches.len(), 2, "{hatches:?}");
        assert_eq!(hatches[0].0, red);
        assert_eq!(hatches[1].0, blue);
        assert!(hatches[0].1[0].0.abs() <= 1e-6, "{hatches:?}");
        assert!((hatches[1].1[0].0 - std::f64::consts::FRAC_PI_2).abs() <= 1e-6, "{hatches:?}");

        // Red, blue, red stay three HATCHes in paint order: the second red lies above the blue.
        let hatches = import(
            cell,
            "1 0 0 RG 0 2 m 10 2 l S 0 0 1 RG 5 0 m 5 10 l S 1 0 0 RG 0 7 m 10 7 l S",
        );
        let colours: Vec<Color> = hatches.iter().map(|h| h.0).collect();
        assert_eq!(colours, vec![red, blue, red], "{hatches:?}");
    }

    #[test]
    fn tiling_patterns_fuse_across_the_angle_wrap_and_draw_each_line_once_1776() {
        let cell = "/BBox [0 0 10 10] /XStep 10 /YStep 10";
        let import = |dict: &str, tile: &str| {
            let out = export_page(tiling_pattern_pdf(dict, tile), 1);
            assert_eq!(out.unsupported_patterns, 0, "{tile}");
            pattern_hatches(&out)
        };

        // The second half dips by 1e-5, so its family sits just below π while the first is at 0;
        // the two halves still draw the line solid.
        let hatches = import(cell, "0 5 m 5 5 l S 5 5.00001 m 10 5 l S");
        assert_eq!(hatches.len(), 1, "{hatches:?}");
        assert_eq!(hatches[0].1.len(), 1, "{hatches:?}");
        assert!(hatches[0].1[0].2.is_empty(), "solid across the wrap: {hatches:?}");

        // Two halves fused onto a line a full stroke already draws leave one solid family.
        let hatches = import(cell, "0 5 m 10 5 l S 0 5 m 5 5 l S 5 5 m 10 5 l S");
        assert_eq!(hatches.len(), 1, "{hatches:?}");
        assert_eq!(hatches[0].1.len(), 1, "{hatches:?}");
        assert!(hatches[0].1[0].2.is_empty(), "{hatches:?}");

        // A genuine dash shorter than 0.01 is drawn, not dropped as a zero-length one.
        let hatches = import(cell, "[0.005 4.995] 0 d 0 5 m 10 5 l S");
        assert_eq!(hatches.len(), 1, "{hatches:?}");
        let (duty, gaps) = dash_duty_and_phase_gaps(&hatches[0].1);
        assert_fractions(&duty, &[0.0005, 0.0005], "short dash duty");
        assert_fractions(&gaps, &[0.5], "short dash starts");

        // A rectangular clip drawn with an extra point on one side is still a rectangle.
        let hatches = import(cell, "0 0 m 2 0 l 5 0 l 5 10 l 0 10 l h W n 0 5 m 10 5 l S");
        assert_eq!(hatches.len(), 1, "{hatches:?}");
        let (duty, _) = dash_duty_and_phase_gaps(&hatches[0].1);
        assert_fractions(&duty, &[0.5], "collinear-point clip duty");
    }

    #[test]
    fn tiling_patterns_a_hatch_cannot_draw_stay_counted_as_unsupported_1776() {
        let cell = "/BBox [0 0 10 10] /XStep 10 /YStep 10";
        for tile in [
            // A triangular clip cuts the strokes into a shape no line family carries.
            "0 0 m 10 0 l 5 10 l h W n 0 5 m 10 5 l S",
            // Round-capped zero-length dashes are dots.
            "1 J [0 2] 0 d 0 5 m 10 5 l S",
        ] {
            let out = export_page(tiling_pattern_pdf(cell, tile), 1);
            assert_eq!(out.unsupported_patterns, 1, "{tile}");
            assert!(pattern_hatches(&out).is_empty(), "{tile}");
        }
    }
}
