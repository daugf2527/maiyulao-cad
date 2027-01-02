//! v9.0 Style-Aware Rich Scene Intermediate Representation (`RichSceneIR`)
//! and 6 Core Fidelity Engines powered by `acadrust 0.7.0`:
//!
//! 1. `SortOrderIndex` (`SORTENTSTABLE` / `DRAWORDER`) — exact AutoCAD draw-order preservation.
//! 2. `linetype` (`LineTypeComplexData`) — municipal/civil complex text & shape linetypes.
//! 3. `builtin_shx` — license-clean embedded single-stroke engineering & `ltypeshp` glyphs.
//! 4. `raster_vpclip` — safe `image 0.25` `RasterImage` decoding/clipping & non-rectangular `VPCLIP`.
//! 5. `explode_bridge` — `EntityType::explode()` for block-less `Dimension` & 3D ACIS wireframes.
//! 6. `normalize` — single lossless frontend normalizing `CadDocument` (+ XREF + XCLIP + VPCLIP
//!    + SORTENTSTABLE + MINSERT + HATCH + TABLE + DIMENSION) into a unified `RichSceneIR`
//!    consumed by all downstream rendering/export backends (`svg_labels`, `pdf_export`, `render`, `tiles`).

pub use cad_shx::builtin_shx;
pub mod explode_bridge;
mod hatch_limits;
pub(crate) use hatch_limits::HatchLimits;
pub mod linetype;
pub mod normalize;
mod origins;
pub mod raster_vpclip;
pub(crate) mod text_layout;
mod underlay;

use origins::Origins;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

pub use cad_kernel::sort_order::SortOrderIndex;

/// A polyline width no larger than this is no width: the segment is drawn as a line.
pub(crate) const THIN_WIDTH: f64 = 1e-6;
pub use normalize::{build_rich_scene_ir, build_rich_scene_ir_prepared, PreparedLayout};
pub(crate) use normalize::build_rich_scene_ir_prepared_with_font;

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
    /// Canonical IEEE-754 `f64::to_bits()` representation of the positive finite world linetype
    /// scale (`ent_scale * $LTSCALE * vp_lt_scale * insert_scale`, where `vp_lt_scale` applies
    /// only when `$PSLTSCALE == 0` and `insert_scale` is the accumulated block `INSERT` scale,
    /// which AutoCAD applies to dashes like the geometry, #1815; it is `1.0` for a linetype that
    /// can never draw a gap, so solid block members keep sharing one style; a non-uniform `INSERT`
    /// contributes the mean of its axis scales, an approximation of AutoCAD's stretch along
    /// each segment's direction). Storing exact `f64`
    /// bits preserves `Eq + Hash` without `0.001` quantization truncation or `u32` overflow on
    /// micron-scale mechanical or large-coordinate geodetic drawings (`#276`).
    pub linetype_scale_bits: u64,
}

impl StyleEntry {
    /// Canonicalize a world linetype scale into a positive finite `f64::to_bits()` hash key.
    #[inline]
    pub fn encode_lt_scale(scale: f64) -> u64 {
        let s = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        s.to_bits()
    }

    #[inline]
    pub fn world_lt_scale(&self) -> f64 {
        let s = f64::from_bits(self.linetype_scale_bits);
        if s.is_finite() && s > 0.0 { s } else { 1.0 }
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
        linetype_scale_bits: u64,
    ) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        layer_name.hash(&mut h);
        color.hash(&mut h);
        alpha.hash(&mut h);
        lineweight_mm_x100.hash(&mut h);
        linetype_name.hash(&mut h);
        linetype_scale_bits.hash(&mut h);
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
        linetype_scale_bits: u64,
    ) -> StyleId {
        let h = Self::hash_parts(
            layer_name,
            color,
            alpha,
            lineweight_mm_x100,
            linetype_name,
            linetype_scale_bits,
        );
        if let Some(bucket) = self.buckets.get(&h) {
            for &id in bucket {
                if let Some(existing) = self.entries.get(id.0 as usize) {
                    if existing.color == color
                        && existing.alpha == alpha
                        && existing.lineweight_mm_x100 == lineweight_mm_x100
                        && existing.linetype_scale_bits == linetype_scale_bits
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
            linetype_scale_bits,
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
            entry.linetype_scale_bits,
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

/// CAD HATCH gradient geometry family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradientKind {
    Linear,
    Cylinder,
    Spherical,
    Hemispherical,
    Curved,
}

impl GradientKind {
    pub fn from_cad_name(name: &str) -> (Self, bool) {
        let upper = name.trim().to_ascii_uppercase();
        let (inverted, base) = match upper.strip_prefix("INV") {
            Some(rest) => (true, rest),
            None => (false, upper.as_str()),
        };
        let kind = match base {
            "CYLINDER" => Self::Cylinder,
            "SPHERICAL" => Self::Spherical,
            "HEMISPHERICAL" => Self::Hemispherical,
            "CURVED" => Self::Curved,
            _ => Self::Linear,
        };
        (kind, inverted)
    }

    pub fn is_radial(self) -> bool {
        matches!(self, Self::Spherical | Self::Hemispherical)
    }
}

/// Analytical gradient metadata for CAD Gradient HATCH entities (consumed by
/// `tiny-skia`, `vello`, `krilla`, and SVG export). Carries full stop lists so
/// legacy 3+/4-stop files still preview accurately while creation enforces 2 stops.
#[derive(Debug, Clone)]
pub struct GradientFillMeta {
    pub kind: GradientKind,
    pub inverted: bool,
    pub color0: ResolvedColor,
    pub color1: ResolvedColor,
    pub angle_rad: f64,
    pub shift: f64,
    pub stops: Vec<(f32, ResolvedColor)>,
}

impl GradientFillMeta {
    /// Returns sorted, clamped `[0.0, 1.0]` gradient stops with `>= 2` entries,
    /// applying `inverted` reversal and symmetric expansion for `Cylinder`/`Curved`.
    pub fn effective_stops(&self) -> Vec<(f32, ResolvedColor)> {
        let mut out: Vec<(f32, ResolvedColor)> = if self.stops.len() >= 2 {
            self.stops
                .iter()
                .map(|&(p, c)| {
                    let pos = if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 };
                    (pos, c)
                })
                .collect()
        } else {
            vec![(0.0, self.color0), (1.0, self.color1)]
        };
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Per Autodesk AcDbHatch: SPHERICAL/HEMISPHERICAL evaluate t = 1 - r,
        // placing stop 1.0 (color1) at the center (r = 0) and stop 0.0 (color0) at the edge (r = 1).
        // INV* flips direction back via XOR so INVSPHERICAL/INVHEMISPHERICAL place color0 at center.
        // Before the mirroring below: reversing its c0, c1, c0 would leave INVCYLINDER like CYLINDER.
        if self.kind.is_radial() ^ self.inverted {
            out = out
                .into_iter()
                .rev()
                .map(|(p, c)| ((1.0 - p).clamp(0.0, 1.0), c))
                .collect();
        }
        if matches!(self.kind, GradientKind::Cylinder | GradientKind::Curved) && out.len() == 2 {
            // AutoCAD GFSHIFT (group code 461): 0.0 = centered (0.5), 1.0 = shifted left (~0.25).
            let mid = if self.shift.is_finite() && (0.0..=1.0).contains(&self.shift) {
                0.5 - 0.25 * (self.shift as f32)
            } else {
                0.5
            };
            let c0 = out[0].1;
            let c1 = out[1].1;
            out = vec![(0.0, c0), (mid, c1), (1.0, c0)];
        }
        out
    }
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
        /// Optional analytical world-space cubic Béziers (`kurbo` / spline fit) for smooth PDF `"c"` curves.
        bezier_cubics: Option<Box<Vec<[[f64; 2]; 4]>>>,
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

/// Both painters need the complete set of rings for parity and winding fills.
/// Never paint a partial projection, even if it still has a valid exterior.
pub(crate) fn paint_fill_rings<'a>(
    source: &'a [Vec<[f64; 2]>],
    geometry: Option<cad_kernel::CanonicalGeometry>,
    fallbacks: &mut usize,
) -> std::borrow::Cow<'a, [Vec<[f64; 2]>]> {
    let rings = geometry.as_ref().map(cad_kernel::canonical_fill_rings).unwrap_or_default();
    if rings.len() < source.len() {
        let drawable = |ring: &&Vec<[f64; 2]>| {
            ring.len() >= 3 && ring.iter().all(|p| p[0].is_finite() && p[1].is_finite())
        };
        if rings.iter().filter(drawable).count() < source.iter().filter(drawable).count() {
            *fallbacks += 1;
            return std::borrow::Cow::Borrowed(source);
        }
    }
    std::borrow::Cow::Owned(rings)
}

pub(crate) fn report_fill_fallbacks(count: usize, reasons: &mut Vec<String>) {
    if count > 0 {
        reasons.push(format!("canonical_fill_fallback({count})"));
    }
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

    /// Project the primitive into the shared canonical geometry contract. This keeps every
    /// closed ring, hole, and disconnected component available to non-paint consumers.
    pub fn canonical_geometry(&self) -> Option<cad_kernel::CanonicalGeometry> {
        match self {
            Self::StrokePolyline { pts, closed, .. } if *closed && pts.len() >= 3 => {
                Some(cad_kernel::CanonicalGeometry::Polygons {
                    polygons: vec![cad_kernel::CanonicalPolygon {
                        exterior: pts.clone(),
                        holes: Vec::new(),
                    }],
                })
            }
            Self::StrokePolyline { pts, closed, .. } if pts.len() >= 2 => {
                Some(cad_kernel::CanonicalGeometry::Polyline {
                    points: pts.clone(),
                    closed: *closed,
                })
            }
            Self::StrokeSegments(data) => Some(cad_kernel::CanonicalGeometry::Segments {
                segments: data.segments.clone(),
            }),
            Self::FilledContours { contours, .. } if !contours.is_empty() => {
                let polygons = cad_kernel::canonical_polygons_from_rings(contours);
                (!polygons.is_empty()).then_some(cad_kernel::CanonicalGeometry::Polygons { polygons })
            }
            Self::WipeoutMask { polygon, .. } if polygon.len() >= 3 => {
                Some(cad_kernel::CanonicalGeometry::Polygons {
                    polygons: vec![cad_kernel::CanonicalPolygon {
                        exterior: polygon.clone(),
                        holes: Vec::new(),
                    }],
                })
            }
            Self::Circle { center, radius, .. } => Some(cad_kernel::CanonicalGeometry::Circle {
                center: *center,
                radius: *radius,
            }),
            Self::RasterQuad(_) | Self::PointMarker { .. } | Self::PositionedText(_) => None,
            _ => None,
        }
    }

    /// Shared 2D length and area of `geometry`, this primitive's [`Self::canonical_geometry`].
    ///
    /// A closed `StrokePolyline` and a `WipeoutMask` project to the same `Polygons` shape as a
    /// fill, so the shape alone cannot tell them apart. Only a `FilledContours` is painted as a
    /// fill, so only it is measured as the region its painters fill under its own rule; every
    /// other primitive keeps the kernel metrics, the `|signed area|` SceneIR gives a closed
    /// outline (#1156).
    pub fn canonical_metrics_checked(
        &self,
        geometry: &cad_kernel::CanonicalGeometry,
    ) -> (f64, f64, bool) {
        match self {
            Self::FilledContours { fill_rule, .. } => {
                let rule = match fill_rule {
                    RichFillRule::EvenOdd => crate::scene_ir::PathFillRule::EvenOdd,
                    RichFillRule::Winding => crate::scene_ir::PathFillRule::NonZero,
                };
                crate::scene_ir::canonical_fill_metrics_checked(geometry, rule)
            }
            _ => {
                let (length, area) = cad_kernel::canonical_geometry_metrics(geometry);
                (length, area, false)
            }
        }
    }

    pub fn canonical_metrics(&self, geometry: &cad_kernel::CanonicalGeometry) -> (f64, f64) {
        let (length, area, _) = self.canonical_metrics_checked(geometry);
        (length, area)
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
    /// Enable screen-space pixel error decimation & tiny sub-block HLOD proxies for raster outputs.
    pub allow_raster_lod: bool,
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
    /// Include entities on non-plotting layers (`Defpoints` or `Layer.is_plottable == false`).
    /// Defaults to `false`, matching AutoCAD / BricsCAD Plot and PDF output semantics.
    pub include_nonplot: bool,
    /// Skip emitting 2D wireframe strokes for `3DSOLID`/`SURFACE`/`BODY` when already rendered
    /// by the shaded Z-buffer pass (`render_3d_zbuf`).
    pub skip_acis_wireframe: bool,
    /// Host document handles actually shaded by `render_3d_zbuf` (never XREF child solids).
    pub shaded_3d_handles: Option<std::collections::HashSet<acadrust::Handle>>,
}

impl Default for RichBuildOptions {
    fn default() -> Self {
        Self {
            px_per_unit: 1.0,
            cull_bbox: None,
            view_span_world: 1000.0,
            allow_subpixel_cull: false,
            allow_mega_guard: false,
            allow_raster_lod: false,
            text_only: false,
            expand_complex_linetypes: true,
            generate_hatch_patterns: true,
            decode_rasters: true,
            shx_dir: None,
            layer_filter: None,
            include_nonplot: false,
            skip_acis_wireframe: false,
            shaded_3d_handles: None,
        }
    }
}

#[derive(Clone, Default)]
struct CachedCanonicalCell(std::sync::Arc<std::sync::OnceLock<cad_kernel::CanonicalScene>>);

impl std::fmt::Debug for CachedCanonicalCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedCanonicalCell")
            .field("initialized", &self.0.get().is_some())
            .finish()
    }
}

/// Unified style-aware Rich Scene IR produced by the single frontend normalizer.
#[derive(Debug, Clone)]
pub struct RichSceneIR {
    /// Canonical source path used to bind render/PDF evidence to the input snapshot.
    pub path: String,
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
    pub viewport_rendered: bool,
    pub(crate) wide_dash_fallbacks: normalize::WideDashFallbacks,
    pub unsupported_count: usize,
    pub unsupported_kinds: Vec<&'static str>,
    pub used_draworder: bool,
    pub complex_linetype_texts: usize,
    pub(crate) linetype_rep_limits: linetype::RepLimitHits,
    pub exploded_fallbacks: usize,
    pub raster_quads: usize,
    pub nonrect_vpclips: usize,
    pub(crate) hatch_limits: HatchLimits,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub unresolved_block_refs: usize,
    pub hidden_layer_entity_count: usize,
    pub hidden_by_layer: BTreeMap<String, usize>,
    cached_canonical: CachedCanonicalCell,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BlockSkips {
    pub cycles: usize,
    pub depth: usize,
    pub unresolved: usize,
}

impl RichSceneIR {
    pub(crate) fn block_skips(&self) -> BlockSkips {
        BlockSkips {
            cycles: self.cycle_refs_count,
            depth: self.depth_truncated_count,
            unresolved: self.unresolved_block_refs,
        }
    }

    /// Never publish a partial drawing after a single MTEXT exceeded the layout budget,
    /// or after a DIMENSION's graphics exceeded the expansion budget its bounds enforce.
    pub(crate) fn check_publish_limits(&self) -> Result<(), String> {
        if self.unsupported_kinds.contains(&"MTEXT_RUN_LIMIT") {
            return Err("ResourceLimit: MTEXT exceeds the styled text run limit".to_owned());
        }
        if self.unsupported_kinds.contains(&"DIMENSION_EXPANSION_LIMIT") {
            let limit = crate::CadError::resource_limit(cad_scene_ir::DIMENSION_EXPANSION_LIMIT);
            return Err(limit.to_string());
        }
        crate::cache_version::check_cancelled()
    }

    /// Borrow the lazily materialized [`cad_kernel::CanonicalScene`] view (cached on demand).
    pub fn canonical_scene(&self) -> &cad_kernel::CanonicalScene {
        self.cached_canonical.0.get_or_init(|| self.to_canonical_scene())
    }

    fn canonical_warnings(
        &self,
        invalid_parents: usize,
        invalid_clips: usize,
        fill_overlay_fallbacks: usize,
    ) -> Vec<String> {
        let mut degraded_reasons = Vec::new();
        if self.unresolved_block_refs > 0 {
            degraded_reasons.push(crate::DegradedReasonKind::UnresolvedBlockRefs
                .format_with_count(self.unresolved_block_refs));
        }
        self.hatch_limits.append_reason(&mut degraded_reasons);
        if invalid_parents != 0 {
            degraded_reasons.push(format!("canonical_invalid_clip_parent({invalid_parents})"));
        }
        self.wide_dash_fallbacks.append_reasons(&mut degraded_reasons);
        if invalid_clips != 0 {
            degraded_reasons.push(format!("canonical_unresolved_clip({invalid_clips})"));
        }
        if fill_overlay_fallbacks != 0 {
            degraded_reasons.push(format!("canonical_fill_overlay_fallback({fill_overlay_fallbacks})"));
        }
        self.linetype_rep_limits.append_reason(&mut degraded_reasons);
        degraded_reasons
    }

    fn canonical_entity(
        &self,
        prim: &RichPrimitive,
        source: Option<(u64, usize, usize)>,
        paths: &mut rustc_hash::FxHashMap<usize, (Arc<[String]>, Arc<[String]>)>,
        clips_len: usize,
    ) -> (Option<cad_kernel::CanonicalEntity>, bool, bool) {
        let Some(bbox) = prim.world_bbox() else {
            return (None, false, false);
        };
        let style_id = prim.style_id().0;
        let layer = self
            .styles
            .get(prim.style_id())
            .map(|s| s.layer_name.clone())
            .unwrap_or_default();
        let (clip_id, invalid_clip) = match prim.clip_id() {
            None => (0, false),
            Some(c) if (c as usize) < clips_len && c < u16::MAX as u32 => (c as u16 + 1, false),
            Some(_) => (0, true),
        };
        let (etype, text, handle_hex, flags) = canonical_primitive_meta(prim);
        let (handle, path_id, source_document_id) = source.map_or_else(
            || (u64::from_str_radix(&handle_hex, 16).unwrap_or(0), 0, 0),
            |(handle, path, source_document_id)| (handle, path, source_document_id),
        );
        let (block_path, insert_handle_path) =
            paths.entry(path_id).or_insert_with(|| self.origins.path(path_id)).clone();
        let geometry = prim.canonical_geometry();
        let (length, area, fill_overlay_fallback) = geometry
            .as_ref()
            .map(|geometry| prim.canonical_metrics_checked(geometry))
            .unwrap_or((0.0, 0.0, false));
        (
            Some(cad_kernel::CanonicalEntity {
                source_document_id,
                handle,
                etype: etype.to_string(),
                layer,
                bbox,
                length,
                area,
                geometry,
                text,
                block_path,
                insert_handle_path,
                style_id,
                clip_id,
                flags,
            }),
            invalid_clip,
            fill_overlay_fallback,
        )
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
        let mut fill_overlay_fallbacks = 0usize;
        let mut entities = Vec::with_capacity(self.primitives.len());
        let mut ranges = self.origins.runs.0.iter().peekable();
        let mut paths = rustc_hash::FxHashMap::default();
        for (index, prim) in self.primitives.iter().enumerate() {
            while ranges.peek().is_some_and(|r| r.0.end <= index) {
                ranges.next();
            }
            let source = ranges.peek().filter(|r| r.0.contains(&index)).map(|(_, source)| *source);
            let (entity, invalid, fill_fallback) =
                self.canonical_entity(prim, source, &mut paths, clips.len());
            invalid_clips += usize::from(invalid);
            fill_overlay_fallbacks += usize::from(fill_fallback);
            if let Some(entity) = entity {
                entities.push(entity);
            }
        }
        let degraded_reasons =
            self.canonical_warnings(invalid_parents, invalid_clips, fill_overlay_fallbacks);
        crate::scene_ir::build_canonical_scene_shared(
            crate::scene_ir::CanonicalProjectionSpec {
                path: self.path.clone(),
                active_layout: self.active_layout.clone(),
                ucs_deg: self.ucs_deg,
                styles,
                clips,
                entities,
                diagnostics: cad_kernel::CanonicalDiagnostics {
                    depth_truncated_count: self.depth_truncated_count,
                    cycle_refs_count: self.cycle_refs_count,
                    invalid_entities_skipped: 0,
                    occluded_entities_count: 0,
                    bbox_outliers_excluded: 0,
                    degraded_reasons,
                },
                shared_rtree: None,
            },
        )
    }
}

fn canonical_primitive_meta(
    prim: &RichPrimitive,
) -> (&'static str, Option<String>, String, u16) {
    match prim {
        RichPrimitive::StrokePolyline { closed, .. } => (
            "POLYLINE",
            None,
            String::new(),
            u16::from(*closed) * cad_kernel::canonical_scene::FLAG_CLOSED,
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Hatch, Line, Text};
    use acadrust::objects::{Dictionary, ObjectType, SortEntitiesTable};
    use acadrust::tables::{LineType, LineTypeComplexContent, LineTypeComplexData, LineTypeElement};
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, EntityType, Handle};
    use std::path::Path;

    #[test]
    fn canonical_projection_keeps_crossing_holes_for_even_odd_paint() {
        fn pixels(rings: &[Vec<[f64; 2]>]) -> Vec<u8> {
            use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Transform};
            let mut path = PathBuilder::new();
            for ring in rings {
                path.move_to(ring[0][0] as f32, ring[0][1] as f32);
                for &[x, y] in &ring[1..] {
                    path.line_to(x as f32, y as f32);
                }
                path.close();
            }
            let mut image = Pixmap::new(120, 120).unwrap();
            image.fill_path(
                &path.finish().unwrap(),
                &Paint::default(),
                FillRule::EvenOdd,
                Transform::from_scale(10., 10.),
                None,
            );
            image.data().to_vec()
        }

        // P's probe belongs to A, but C is in the part of P beyond A's notch.
        let source = vec![
            vec![[0., 0.], [10., 0.], [10., 6.], [4., 6.], [4., 10.], [0., 10.]],
            vec![[5., 1.], [9., 1.], [9., 9.], [5., 9.]],
            vec![[6., 7.], [8., 7.], [8., 8.], [6., 8.]],
        ];
        for order in [[0, 1, 2], [2, 1, 0]] {
            let contours: Vec<_> = order.iter().map(|&i| source[i].clone()).collect();
            let primitive = RichPrimitive::FilledContours {
                contours: contours.clone(),
                fill_rule: RichFillRule::EvenOdd,
                use_fill_palette: true,
                alpha_override: None,
                gradient: None,
                style: StyleId(0),
                clip_id: None,
            };
            let geometry = primitive.canonical_geometry().unwrap();
            // The canonical entity measures the region it paints: even-odd 66, not 76 - 32 - 2.
            let (_, area) = primitive.canonical_metrics(&geometry);
            assert!((area - 66.).abs() < 1e-6, "area={area}");
            let mut count = 0;
            let rings = paint_fill_rings(&contours, Some(geometry), &mut count);
            assert_eq!(count, 0);
            assert_eq!(rings.len(), 3);
            assert!(contours.iter().all(|c| rings.contains(c)));
            assert!(pixels(&rings) == pixels(&source), "even-odd pixels changed");
        }
    }

    /// The projection of a `FilledContours` keeps every ring either painter can draw, so the
    /// source fallback stays a guard for foreign geometry and never fires for real fills.
    #[test]
    fn canonical_projection_of_filled_contours_never_falls_back() {
        let square = |x: f64, y: f64, s: f64| vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s]];
        let contours = vec![
            square(0., 0., 10.),
            square(0., 0., 10.),
            Vec::new(),
            vec![[1., 1.], [2., 1.], [3., 1.]],
            vec![[f64::NAN, 2.], [3., 2.], [3., 3.]],
            square(2., 2., 6.),
            square(3., 3., 4.),
            square(4., 4., 2.),
        ];
        for fill_rule in [RichFillRule::EvenOdd, RichFillRule::Winding] {
            let primitive = RichPrimitive::FilledContours {
                contours: contours.clone(),
                fill_rule,
                use_fill_palette: true,
                alpha_override: None,
                gradient: None,
                style: StyleId(0),
                clip_id: None,
            };
            let mut count = 0;
            let rings = paint_fill_rings(&contours, primitive.canonical_geometry(), &mut count);
            assert_eq!(count, 0);
            // Only the empty ring is left out; it has nothing to paint.
            assert_eq!(rings.len(), contours.len() - 1);
            let finite = |c: &&Vec<[f64; 2]>| !c.is_empty() && c.iter().all(|p| p[0].is_finite());
            assert!(contours.iter().filter(finite).all(|c| rings.contains(c)));
        }
    }

    #[test]
    fn canonical_projection_incomplete_fill_uses_source_and_reports_once() {
        let outer = vec![[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
        let partial = || Some(cad_kernel::CanonicalGeometry::Polyline {
            points: outer.clone(),
            closed: true,
        });
        let source = [outer.clone(), vec![[2., 2.], [3., 2.], [3., 3.]]];
        let mut count = 0;
        let rings = paint_fill_rings(&source, partial(), &mut count);
        assert_eq!(rings.as_ref(), &source);
        let invalid = [outer.clone(), Vec::new()];
        assert_eq!(paint_fill_rings(&invalid, partial(), &mut count).len(), 1);
        let mut reasons = Vec::new();
        report_fill_fallbacks(count, &mut reasons);
        assert_eq!(reasons, ["canonical_fill_fallback(1)"]);
    }

    /// #1156 review: a closed `StrokePolyline` and a `WipeoutMask` project to the same `Polygons`
    /// shape as a fill, but only `FilledContours` is painted as one. Through the real projection,
    /// the outlines keep SceneIR's `|signed area|` (bow tie 0, figure eight 48 - 16 = 32) while the
    /// fill measures what its painters fill under its own rule (both lobes: 50 and 64).
    #[test]
    fn canonical_entities_measure_only_fills_by_their_painted_region() {
        let bow_tie = vec![[0., 0.], [10., 10.], [10., 0.], [0., 10.]];
        let figure_eight = vec![[0., 0.], [16., 16.], [8., 0.], [0., 8.]];
        let stroke = |pts: &Vec<[f64; 2]>| RichPrimitive::StrokePolyline {
            pts: pts.clone(),
            closed: true,
            width_mul: 1.0,
            constant_width_world: 0.0,
            force_solid: false,
            explicit_dash_px: None,
            bezier_cubics: None,
            style: StyleId(0),
            clip_id: None,
        };
        let wipeout = |pts: &Vec<[f64; 2]>| RichPrimitive::WipeoutMask {
            polygon: pts.clone(),
            style: StyleId(0),
            clip_id: None,
        };
        let filled = |pts: &Vec<[f64; 2]>, fill_rule| RichPrimitive::FilledContours {
            contours: vec![pts.clone()],
            fill_rule,
            use_fill_palette: true,
            alpha_override: None,
            gradient: None,
            style: StyleId(0),
            clip_id: None,
        };
        let doc = acadrust::CadDocument::new();
        let mut rich = build_rich_scene_ir(&doc, Path::new(""), "Model", false, None).unwrap();
        rich.primitives.clear();
        let mut expected = Vec::new();
        for (ring, outline, painted) in [(&bow_tie, 0., 50.), (&figure_eight, 32., 64.)] {
            rich.primitives.extend([
                stroke(ring),
                wipeout(ring),
                filled(ring, RichFillRule::EvenOdd),
                filled(ring, RichFillRule::Winding),
            ]);
            expected.extend([outline, outline, painted, painted]);
        }
        for prim in &rich.primitives {
            let geometry = prim.canonical_geometry().unwrap();
            assert!(matches!(geometry, cad_kernel::CanonicalGeometry::Polygons { .. }), "{geometry:?}");
            if !matches!(prim, RichPrimitive::FilledContours { .. }) {
                assert_eq!(prim.canonical_metrics(&geometry), cad_kernel::canonical_geometry_metrics(&geometry));
            }
        }
        let view = rich.to_canonical_scene();
        assert_eq!(view.entities.len(), expected.len());
        for (entity, want) in view.entities.iter().zip(expected) {
            assert!((entity.area - want).abs() < 1e-6, "{}: area {} != {want}", entity.etype, entity.area);
        }
    }

    /// Under `Winding` the painters fill same-direction nested rings twice over and overlapping
    /// rings as their union, so the canonical area follows the fill's own rule, not even-odd.
    #[test]
    fn canonical_fill_area_follows_the_primitive_fill_rule() {
        let square = |x: f64, y: f64, s: f64| vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s]];
        let clockwise = |mut ring: Vec<[f64; 2]>| {
            ring.reverse();
            ring
        };
        for (contours, even_odd, winding) in [
            (vec![square(0., 0., 10.), square(2., 2., 6.)], 64., 100.),
            (vec![square(0., 0., 10.), clockwise(square(2., 2., 6.))], 64., 64.),
            (vec![square(0., 0., 10.), square(5., 5., 10.)], 150., 175.),
        ] {
            for (fill_rule, want) in [(RichFillRule::EvenOdd, even_odd), (RichFillRule::Winding, winding)] {
                let primitive = RichPrimitive::FilledContours {
                    contours: contours.clone(),
                    fill_rule,
                    use_fill_palette: true,
                    alpha_override: None,
                    gradient: None,
                    style: StyleId(0),
                    clip_id: None,
                };
                let geometry = primitive.canonical_geometry().unwrap();
                let (_, area) = primitive.canonical_metrics(&geometry);
                assert!((area - want).abs() < 1e-6, "{fill_rule:?} {contours:?}: area {area} != {want}");
            }
        }
    }

    #[test]
    fn canonical_projection_preserves_holes_and_disconnected_regions() {
        let outer = vec![[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
        let hole = vec![[2., 2.], [8., 2.], [8., 8.], [2., 8.]];
        let disjoint = vec![[20., 0.], [23., 0.], [23., 3.], [20., 3.]];
        let primitive = RichPrimitive::FilledContours {
            contours: vec![outer, hole, disjoint],
            fill_rule: RichFillRule::EvenOdd,
            use_fill_palette: true,
            alpha_override: None,
            gradient: None,
            style: StyleId(0),
            clip_id: None,
        };
        let geometry = primitive.canonical_geometry().expect("canonical polygons");
        let cad_kernel::CanonicalGeometry::Polygons { polygons } = &geometry else {
            panic!("expected polygon geometry");
        };
        assert_eq!(polygons.len(), 2);
        assert_eq!(polygons[0].holes.len(), 1);
        let (length, area) = cad_kernel::canonical_geometry_metrics(&geometry);
        assert!((length - 76.).abs() < 1e-9, "length={length}");
        assert!((area - 73.).abs() < 1e-9, "area={area}");
        assert_eq!(
            cad_kernel::canonical_fill_rings(&geometry).len(),
            3,
            "canonical fill consumers must receive shell, hole and disconnected rings"
        );
    }

    #[test]
    fn canonical_projection_keeps_source_document_identity_for_xref_runs() {
        let doc = acadrust::CadDocument::new();
        let mut rich = build_rich_scene_ir(&doc, Path::new(""), "Model", false, None).unwrap();
        rich.primitives = vec![RichPrimitive::StrokePolyline {
            pts: vec![[0., 0.], [10., 0.]],
            closed: false,
            width_mul: 1.0,
            constant_width_world: 0.0,
            force_solid: false,
            explicit_dash_px: None,
            bezier_cubics: None,
            style: StyleId(0),
            clip_id: None,
        }];
        rich.origins.runs.record(0..1, Some((42, 0, 7)));
        let view = rich.to_canonical_scene();
        assert_eq!(view.entities.len(), 1);
        assert_eq!(view.entities[0].handle, 42);
        assert_eq!(view.entities[0].source_document_id, 7);
    }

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
        let index = SortOrderIndex::from_tables(HashMap::from([(block.value(), &table)]));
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
        let h_text = doc.add_entity(EntityType::Text(Box::new(t))).unwrap();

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
    fn test_style_entry_lt_scale_preserves_micron_and_geodetic_range() {
        let mut table = StyleTable::new();
        let micron = 1.25e-5_f64;
        let geodetic = 5.5e8_f64;
        let id_micron = table.intern_ref(
            "0",
            ResolvedColor::Aci(7),
            255,
            None,
            "dashed",
            StyleEntry::encode_lt_scale(micron),
        );
        let id_geo = table.intern_ref(
            "0",
            ResolvedColor::Aci(7),
            255,
            None,
            "dashed",
            StyleEntry::encode_lt_scale(geodetic),
        );
        let id_nan = table.intern_ref(
            "0",
            ResolvedColor::Aci(7),
            255,
            None,
            "dashed",
            StyleEntry::encode_lt_scale(f64::NAN),
        );
        assert_ne!(id_micron, id_geo);
        assert_eq!(table.get(id_micron).unwrap().world_lt_scale(), micron);
        assert_eq!(table.get(id_geo).unwrap().world_lt_scale(), geodetic);
        assert_eq!(table.get(id_nan).unwrap().world_lt_scale(), 1.0);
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
        let gas: Vec<_> = ir
            .primitives
            .iter()
            .filter_map(|p| match p {
                RichPrimitive::PositionedText(d) if d.text == "GAS" => Some(d),
                _ => None,
            })
            .collect();
        assert!(!gas.is_empty());
        // Origin = end of the carrying 4.0 gap (12 + 4) plus X=-1.5, Y=-1.0, laid out from the
        // baseline start: the text fills the gap instead of straddling the 0..12 dash.
        let first = gas[0];
        assert!((first.anchor_world[0] - 14.5).abs() < 1e-9, "{:?}", first.anchor_world);
        assert!((first.anchor_world[1] + 1.0).abs() < 1e-9, "{:?}", first.anchor_world);
        assert_eq!((first.align_x, first.align_y), (0.0, 0.0));
        assert_eq!(first.etype, "LINETYPE");
    }

    #[test]
    fn canonical_scene_reports_fill_overlay_fallback() {
        let m = 2e12_f64;
        let doc = acadrust::CadDocument::new();
        let mut rich = build_rich_scene_ir(&doc, Path::new(""), "Model", false, None).unwrap();
        rich.primitives.clear();
        rich.primitives.push(RichPrimitive::FilledContours {
            contours: vec![vec![[m, m], [m + 10.0, m + 10.0], [m + 10.0, m], [m, m + 10.0]]],
            fill_rule: RichFillRule::EvenOdd,
            use_fill_palette: true,
            alpha_override: None,
            gradient: None,
            style: StyleId(0),
            clip_id: None,
        });
        let scene = rich.to_canonical_scene();
        assert!(
            scene.diagnostics.degraded_reasons.contains(&"canonical_fill_overlay_fallback(1)".to_string()),
            "degraded_reasons={:?}",
            scene.diagnostics.degraded_reasons
        );
    }
}
