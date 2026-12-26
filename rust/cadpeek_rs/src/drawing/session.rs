//! Native chunked `CadDocument` builder and zero-R-Tree bounding-box scanner.
//!
//! Eliminates internal JS-array / JSON DOM accumulation when scripts create large drawings:
//! non-deferred entities (`line`, `circle`, `arc`, `polyline`, `text`, `mtext`, `point`,
//! `ellipse`, `spline`, `hatch`, `wipeout`, `table`, `multileader`, `attdef`, and static
//! `insert` referencing already-defined blocks) are parsed and inserted directly into
//! `acadrust::CadDocument`, while `dimension`, `leader`, unresolved `insert`, and
//! `id`/`snaps`/`chain`-bearing entities stay deferred until `save()` so global
//! `dimension_height` inference remains order-independent.

use super::{
    batch::Batch,
    dimensions, document, entities,
    entities::{block_record, point, positive, valid_name},
    layouts, properties,
    schema::{Block, Item, LayerSpec, LineTypeSpec, Shape, Sheet, Style, TextStyleSpec},
};
use acadrust::{tables::TextStyle, CadDocument, Color, DxfVersion, EntityType, Handle, Layer, Vector2};
use cad_scene_ir::decode_ctx::DocDecodeCtx;
use cad_scene_ir::geometry_core::{dimension_bounds_2d, leaf_entity_bbox_mat4};
use cad_scene_ir::transform::Mat4;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

pub(crate) const HARD_MAX_DRAWING_ENTITIES: usize = 500_000;
pub(crate) const DEFAULT_GEOM_BUDGET: usize = 1_500_000;
pub(crate) const HARD_MAX_GEOM_BUDGET: usize = 5_000_000;
const MAX_OBSTACLES: usize = 50_000;
const MAX_RETURN_ENTITIES: usize = 10_000;
const MAX_SAMPLE_HANDLES: usize = 32;

/// Validate caller-supplied entity and geometry-expansion ceilings.
pub(crate) fn parse_drawing_limits(
    max_entities: Option<usize>,
    max_geometry_budget: Option<usize>,
) -> Result<(usize, usize), String> {
    let ent_cap = max_entities.unwrap_or(super::MAX_DRAWING_ENTITIES);
    if ent_cap == 0 || ent_cap > HARD_MAX_DRAWING_ENTITIES {
        return Err(format!(
            "max_entities must be within 1..={HARD_MAX_DRAWING_ENTITIES} (got {ent_cap})"
        ));
    }
    let default_budget = if ent_cap > super::MAX_DRAWING_ENTITIES {
        ent_cap.saturating_mul(10).clamp(DEFAULT_GEOM_BUDGET, HARD_MAX_GEOM_BUDGET)
    } else {
        DEFAULT_GEOM_BUDGET
    };
    let budget = max_geometry_budget.unwrap_or(default_budget);
    if budget == 0 || budget > HARD_MAX_GEOM_BUDGET {
        return Err(format!(
            "max_geometry_budget must be within 1..={HARD_MAX_GEOM_BUDGET} (got {budget})"
        ));
    }
    Ok((ent_cap, budget))
}

fn union_bbox(acc: &mut Option<[f64; 4]>, b: (f64, f64, f64, f64)) {
    if !b.0.is_finite() || !b.1.is_finite() || !b.2.is_finite() || !b.3.is_finite() {
        return;
    }
    let bounds = [b.0, b.1, b.2, b.3];
    *acc = Some(acc.map_or(bounds, |a| cad_kernel::geom2d::union_box(a, bounds)));
}

/// The scene walker's default ceiling: a drawing it accepts should not be refused here.
const EXTENTS_MAX_EXPANDED: usize = cad_kernel::expander::DEFAULT_MAX_EXPANDED_ENTITIES;
const EXTENTS_MAX_MEMO_ENTRIES: usize = 50_000;

#[derive(Clone, Copy, Default)]
struct BlockExtent {
    bbox: Option<[f64; 4]>,
    visited: usize,
    max_subdepth: usize,
    any_entity: bool,
    any_non_point: bool,
    has_dimension: bool,
}

struct ExtentsCtx<'a> {
    doc: &'a CadDocument,
    decode: &'a DocDecodeCtx,
    layer_states: Option<&'a HashMap<String, cad_kernel::expander::LayerState>>,
    stack: Vec<String>,
    /// Whether layer "0" content of the block being walked is hidden: it takes the layer of
    /// the enclosing insert, which may be off.
    zero_hidden: bool,
    /// Block extents by lowercase name, one map for each value of `zero_hidden`.
    memo: [HashMap<String, BlockExtent>; 2],
}

impl<'a> ExtentsCtx<'a> {
    fn new(
        doc: &'a CadDocument,
        decode: &'a DocDecodeCtx,
        layer_states: Option<&'a HashMap<String, cad_kernel::expander::LayerState>>,
    ) -> Self {
        Self {
            doc,
            decode,
            layer_states,
            stack: Vec::new(),
            zero_hidden: false,
            memo: Default::default(),
        }
    }
}

/// How the layer of `ent` affects it, as `(blocks_container, hides_leaf)`: a frozen layer hides
/// an insert with everything in it, a layer that is off only what is drawn on it.
fn layer_effect_for_extents(ent: &EntityType, ctx: &ExtentsCtx<'_>, depth: usize) -> (bool, bool) {
    let Some(layer_states) = ctx.layer_states else {
        return (false, false);
    };
    let raw_ly = ent.common().layer.as_str();
    if depth > 0 && (raw_ly.is_empty() || raw_ly == "0") {
        // An insert on a frozen layer is never expanded, so nothing inherits one.
        return (false, ctx.zero_hidden);
    }
    let key = if raw_ly.is_empty() { "0" } else { raw_ly }.to_ascii_lowercase();
    layer_states.get(&key).map_or((false, false), |ls| {
        (cad_kernel::expander::layer_blocks_container(ls), !ls.visible)
    })
}

fn merge_block_extent(dst: &mut BlockExtent, src: BlockExtent, world: &Mat4) {
    dst.any_entity |= src.any_entity;
    dst.any_non_point |= src.any_non_point;
    dst.has_dimension |= src.has_dimension;
    let Some([x0, y0, x1, y1]) = src.bbox else {
        return;
    };
    let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| world.apply_xy(x, y));
    let mut b = (corners[0].0, corners[0].1, corners[0].0, corners[0].1);
    for (x, y) in &corners[1..] {
        b.0 = b.0.min(*x);
        b.1 = b.1.min(*y);
        b.2 = b.2.max(*x);
        b.3 = b.3.max(*y);
    }
    union_bbox(&mut dst.bbox, b);
}

fn get_or_compute_block_extent(
    br: &acadrust::tables::BlockRecord,
    b_low: &str,
    ctx: &mut ExtentsCtx<'_>,
    depth: usize,
) -> Result<BlockExtent, String> {
    let variant = usize::from(ctx.zero_hidden);
    if let Some(&cached) = ctx.memo[variant].get(b_low) {
        return Ok(cached);
    }
    let mut local = BlockExtent::default();
    ctx.stack.push(b_low.to_owned());
    let res = walk_extents_recursive(&br.entity_handles, &Mat4::IDENTITY, ctx, &mut local, depth + 1);
    ctx.stack.pop();
    res?;
    if ctx.memo[variant].len() < EXTENTS_MAX_MEMO_ENTRIES {
        ctx.memo[variant].insert(b_low.to_owned(), local);
    }
    Ok(local)
}

fn expand_insert_extents(
    ins: &acadrust::entities::Insert,
    world: &Mat4,
    ctx: &mut ExtentsCtx<'_>,
    acc: &mut BlockExtent,
    depth: usize,
) -> Result<(), String> {
    match cad_kernel::check_block_expand(depth, &ins.block_name, &ctx.stack) {
        cad_kernel::BlockExpandGuard::Allow => {}
        cad_kernel::BlockExpandGuard::EmptyName => return Ok(()),
        cad_kernel::BlockExpandGuard::DepthExceeded
        | cad_kernel::BlockExpandGuard::CycleDetected => {
            return Err("nested block exceeds geometry budget or depth".into())
        }
    }
    let Some(br) = cad_kernel::resolve_insert_block(ctx.doc, ins) else {
        return Ok(());
    };
    if crate::fidelity_ext::is_xref_block(br) {
        return Ok(());
    }
    const EXTENTS_GRID_LIMIT: u16 = 256;
    let (rows, cols, _) = cad_kernel::minsert_grid_dims(ins, EXTENTS_GRID_LIMIT);
    let cell_count = usize::from(rows).saturating_mul(usize::from(cols));
    let sample_m = world.child_insert_matrix(ins, br.base_point, 0, 0, None);
    let b_low = ins.block_name.to_ascii_lowercase();
    if !sample_m.projects_z() {
        let local = get_or_compute_block_extent(br, &b_low, ctx, depth)?;
        if depth.saturating_add(1).saturating_add(local.max_subdepth) > cad_kernel::MAX_BLOCK_DEPTH {
            return Err("nested block exceeds geometry budget or depth".into());
        }
        acc.max_subdepth = acc.max_subdepth.max(local.max_subdepth.saturating_add(1));
        acc.visited = acc.visited.saturating_add(local.visited.saturating_mul(cell_count));
        if acc.visited > EXTENTS_MAX_EXPANDED {
            return Err(format!("extents walk exceeded {EXTENTS_MAX_EXPANDED} expanded entities"));
        }
        // A rotated local box includes empty corners beyond the dimension text.
        // Project the original points in those cells, retaining full grid budget accounting.
        let axis_aligned = (sample_m.0[1] == 0.0 && sample_m.0[4] == 0.0)
            || (sample_m.0[0] == 0.0 && sample_m.0[5] == 0.0);
        let mut merge_cell = |matrix: &Mat4| -> Result<(), crate::CadError> {
            if local.has_dimension && !axis_aligned {
                let mut projected = BlockExtent::default();
                ctx.stack.push(b_low.clone());
                let res = walk_extents_recursive(&br.entity_handles, matrix, ctx, &mut projected, depth + 1);
                ctx.stack.pop();
                res?;
                merge_block_extent(acc, projected, &Mat4::IDENTITY);
            } else {
                merge_block_extent(acc, local, matrix);
            }
            Ok(())
        };
        if cell_count == 1 {
            merge_cell(&sample_m)?;
        } else {
            let (cells, _) = cad_kernel::expand_insert_corner_cells_se3(
                ins, br.base_point, None, EXTENTS_GRID_LIMIT,
            );
            for cell in cells {
                merge_cell(&world.mul(&cell.mat4))?;
            }
        }
        return Ok(());
    }
    ctx.stack.push(b_low);
    let res = (|| -> Result<(), String> {
        for r in 0..rows {
            for c in 0..cols {
                if acc.visited > EXTENTS_MAX_EXPANDED {
                    return Err(format!("extents walk exceeded {EXTENTS_MAX_EXPANDED} expanded entities"));
                }
                let child_m = world.child_insert_matrix(ins, br.base_point, r, c, None);
                walk_extents_recursive(&br.entity_handles, &child_m, ctx, acc, depth + 1)?;
            }
        }
        Ok(())
    })();
    ctx.stack.pop();
    res
}

fn leaf_extent(
    doc: &CadDocument,
    ent: &EntityType,
    world: &Mat4,
    is_identity: bool,
    decode: &DocDecodeCtx,
) -> Option<(f64, f64, f64, f64)> {
    match ent {
        EntityType::Dimension(d) => dimension_bounds_2d(doc, ent, d, |x, y| world.apply_xy(x, y)),
        _ => leaf_entity_bbox_mat4(ent, world, is_identity, decode),
    }
}

fn visit_extent_entity(
    ent: &EntityType,
    world: &Mat4,
    ctx: &mut ExtentsCtx<'_>,
    acc: &mut BlockExtent,
    depth: usize,
) -> Result<(), String> {
    if ctx.layer_states.is_some() && ent.common().invisible {
        return Ok(());
    }
    let (blocks_container, hides_leaf) = layer_effect_for_extents(ent, ctx, depth);
    if let Some(ins) = cad_kernel::as_insert(ent) {
        if blocks_container {
            return Ok(());
        }
        let outer = std::mem::replace(&mut ctx.zero_hidden, hides_leaf);
        let res = expand_insert_extents(ins, world, ctx, acc, depth);
        ctx.zero_hidden = outer;
        return res;
    }
    if hides_leaf {
        return Ok(());
    }
    let is_identity = depth == 0 || is_planar_identity(world);
    acc.visited = acc.visited.saturating_add(1);
    acc.any_entity = true;
    if !matches!(ent, EntityType::Point(_)) {
        acc.any_non_point = true;
    }
    acc.has_dimension |= matches!(ent, EntityType::Dimension(_));
    if let Some(b) = leaf_extent(ctx.doc, ent, world, is_identity, ctx.decode) {
        union_bbox(&mut acc.bbox, b);
    }
    Ok(())
}

fn walk_extents_recursive(
    handles: &[Handle],
    world: &Mat4,
    ctx: &mut ExtentsCtx<'_>,
    acc: &mut BlockExtent,
    depth: usize,
) -> Result<(), String> {
    for &h in handles {
        if acc.visited % 2048 == 0 {
            crate::cache_version::check_cancelled()?;
        }
        let Some(ent) = ctx.doc.get_entity(h) else {
            continue;
        };
        visit_extent_entity(ent, world, ctx, acc, depth)?;
    }
    Ok(())
}

fn is_planar_identity(m: &Mat4) -> bool {
    m.0 == Mat4::IDENTITY.0
}

/// Compute Model-Space extents directly from `CadDocument` without allocating a
/// `NormalizedScene`, running text stitching, or building R-Trees.
pub(crate) fn fast_model_extents(doc: &CadDocument) -> Result<[f64; 4], String> {
    let Some(ms) = doc.block_records.get("*Model_Space") else {
        return Err("missing *Model_Space block".into());
    };
    let decode = DocDecodeCtx::from_doc(doc, None);
    let t0 = std::time::Instant::now();
    let mut ctx = ExtentsCtx::new(doc, &decode, None);
    let mut acc = BlockExtent::default();
    walk_extents_recursive(&ms.entity_handles, &Mat4::IDENTITY, &mut ctx, &mut acc, 0)?;
    if !acc.any_entity {
        return Err("incomplete or invalid Model geometry".into());
    }
    let [x0, y0, x1, y1] = acc.bbox.ok_or("missing Model extents")?;
    let span = (x1 - x0).max(y1 - y0);
    if !span.is_finite() || (span <= 0.0 && acc.any_non_point) {
        return Err("Model has no representable extent".into());
    }
    if crate::cad_trace::is_enabled() {
        crate::cad_trace::emit(
            "draw.extents.fast",
            json!({
                "visited": acc.visited,
                "cached_blocks": ctx.memo.iter().map(HashMap::len).sum::<usize>(),
                "any_non_point": acc.any_non_point,
                "bbox": [x0, y0, x1, y1],
                "elapsed_us": t0.elapsed().as_micros() as u64,
            }),
        );
    }
    Ok([x0, y0, x1, y1])
}

/// Bounds of the listed objects, including the contents of block references.
pub(super) fn extents_of(doc: &CadDocument, handles: &[Handle]) -> Result<Option<[f64; 4]>, String> {
    let decode = DocDecodeCtx::from_doc(doc, None);
    let mut ctx = ExtentsCtx::new(doc, &decode, None);
    let mut acc = BlockExtent::default();
    walk_extents_recursive(handles, &Mat4::IDENTITY, &mut ctx, &mut acc, 0)?;
    Ok(acc.bbox.filter(|b| b.iter().all(|v| v.is_finite())))
}

/// Compute visible extents for any active layout (Model or PaperSpace) honoring layer
/// visibility/frozen rules without allocating a `NormalizedScene`.
pub(crate) fn fast_visible_layout_extents(
    doc: &CadDocument,
    top_ents: &[&EntityType],
    layer_states: &HashMap<String, cad_kernel::expander::LayerState>,
) -> Result<[f64; 4], String> {
    let decode = DocDecodeCtx::from_doc(doc, None);
    let mut ctx = ExtentsCtx::new(doc, &decode, Some(layer_states));
    let mut acc = BlockExtent::default();
    for &ent in top_ents {
        if acc.visited % 2048 == 0 {
            crate::cache_version::check_cancelled()?;
        }
        visit_extent_entity(ent, &Mat4::IDENTITY, &mut ctx, &mut acc, 0)?;
    }
    let [x0, y0, x1, y1] = acc.bbox.ok_or("missing visible layout extents")?;
    let span = (x1 - x0).max(y1 - y0);
    if !span.is_finite() || (span <= 0.0 && acc.any_non_point) {
        return Err("layout has no representable extent".into());
    }
    Ok([x0, y0, x1, y1])
}

fn insertion_units_code(units: &str) -> Result<i16, String> {
    match units {
        "mm" => Ok(4),
        "cm" => Ok(5),
        "m" => Ok(6),
        "in" => Ok(1),
        "ft" => Ok(2),
        _ => Err("units must be mm, cm, m, in or ft".into()),
    }
}

fn has_snap_expr(v: &Value) -> bool {
    match v {
        Value::Object(map) => map.contains_key("snap"),
        Value::Array(items) => items.iter().any(|it| it.as_object().is_some_and(|m| m.contains_key("snap"))),
        _ => false,
    }
}

fn is_deferred_raw(raw: &Value) -> bool {
    let Some(obj) = raw.as_object() else {
        return true;
    };
    if obj.contains_key("id")
        || obj.contains_key("baseline_from")
        || obj.contains_key("chain")
        || obj.contains_key("snaps")
        || obj.contains_key("of")
        || obj.contains_key("refs")
        || obj.get("associative").and_then(Value::as_bool) == Some(true)
        || obj.values().any(has_snap_expr)
    {
        return true;
    }
    matches!(
        obj.get("type").and_then(Value::as_str),
        Some("dimension" | "leader")
    )
}

fn infer_dimension_height(deferred: &[Value]) -> f64 {
    deferred
        .iter()
        .filter_map(|item| {
            if item["type"] != "dimension" {
                return None;
            }
            let fx = item["from"][0].as_f64()?;
            let fy = item["from"][1].as_f64()?;
            let tx = item["to"][0].as_f64()?;
            let ty = item["to"][1].as_f64()?;
            let span = if !item["axis"].is_null() {
                if item["axis"] == "y" {
                    (fy - ty).abs()
                } else {
                    (fx - tx).abs()
                }
            } else if let Some(deg) = item["rotation_deg"].as_f64() {
                let rad = deg.to_radians();
                ((tx - fx) * rad.cos() + (ty - fy) * rad.sin()).abs()
            } else {
                return None;
            };
            (span > 0.0).then_some(span / 24.0)
        })
        .reduce(f64::min)
        .unwrap_or(2.5)
}

fn item_kind_label(item: &Item) -> &'static str {
    match &item.shape {
        Shape::Point { .. } => "point",
        Shape::Wipeout { .. } => "wipeout",
        Shape::Line { .. } => "line",
        Shape::Rect { .. } => "rect",
        Shape::Polyline { .. } => "polyline",
        Shape::Circle { .. } => "circle",
        Shape::Arc { .. } => "arc",
        Shape::Text { .. } => "text",
        Shape::Attdef { .. } => "attdef",
        Shape::Insert { .. } => "insert",
        Shape::Ellipse { .. } => "ellipse",
        Shape::Spline { .. } => "spline",
        Shape::Hatch { .. } => "hatch",
        Shape::Mtext { .. } => "mtext",
        Shape::Leader { .. } => "leader",
        Shape::Multileader { .. } => "multileader",
        Shape::Table { .. } => "table",
        Shape::Dimension { .. } => "dimension",
    }
}

fn register_text_styles(
    doc: &mut CadDocument,
    text_styles: &[TextStyleSpec],
) -> Result<bool, String> {
    let mut standard_font_set = false;
    for ts in text_styles {
        let name = ts.name.trim().to_string();
        if !valid_name(&name) {
            return Err(format!("invalid text style name '{name}'"));
        }
        if let Some(wf) = ts.width_factor {
            positive(wf, "text style width_factor")?;
        }
        let is_standard = name.eq_ignore_ascii_case("Standard");
        if let Some(existing) = doc.text_styles.get_mut(&name) {
            if let Some(ref f) = ts.font_file {
                let trimmed = f.trim();
                if trimmed.is_empty() {
                    return Err(format!("text style '{name}': font_file must not be empty"));
                }
                existing.font_file = trimmed.into();
                if is_standard {
                    standard_font_set = true;
                }
            }
            if let Some(ref bf) = ts.bigfont_file {
                existing.big_font_file = bf.trim().into();
                if is_standard {
                    standard_font_set = true;
                }
            }
            if let Some(wf) = ts.width_factor {
                existing.width_factor = wf;
            }
        } else {
            let mut style = TextStyle::new(&name);
            if let Some(ref f) = ts.font_file {
                let trimmed = f.trim();
                if trimmed.is_empty() {
                    return Err(format!("text style '{name}': font_file must not be empty"));
                }
                style.font_file = trimmed.into();
            }
            if let Some(ref bf) = ts.bigfont_file {
                style.big_font_file = bf.trim().into();
            }
            if let Some(wf) = ts.width_factor {
                style.width_factor = wf;
            }
            doc.text_styles
                .add(style)
                .map_err(|e| format!("text style '{name}': {e}"))?;
        }
    }
    Ok(standard_font_set)
}

fn apply_text_styles(
    doc: &mut CadDocument,
    font_file: Option<&str>,
    bigfont_file: Option<&str>,
    text_styles: Vec<TextStyleSpec>,
) -> Result<(), String> {
    let mut standard_font_set = false;
    if let Some(style) = doc.text_styles.get_mut("Standard") {
        if let Some(f) = font_file {
            let trimmed = f.trim();
            if trimmed.is_empty() {
                return Err("font_file must not be empty".into());
            }
            style.font_file = trimmed.into();
            standard_font_set = true;
        }
        if let Some(bf) = bigfont_file {
            style.big_font_file = bf.trim().into();
            standard_font_set = true;
        }
    }
    standard_font_set |= register_text_styles(doc, &text_styles)?;
    if !standard_font_set {
        if let Some(style) = doc.text_styles.get_mut("Standard") {
            style.font_file = "simplex.shx".into();
            style.big_font_file = "gbcbig.shx".into();
        }
    }
    Ok(())
}

/// Incremental native `CadDocument` builder backing `DrawingSession` handles.
pub(crate) struct NativeDrawingBuilder {
    units: String,
    max_entities: usize,
    max_geometry_budget: usize,
    doc: CadDocument,
    batch: Batch,
    layer_count: usize,
    block_count: usize,
    block_entity_count: usize,
    block_depths: HashMap<String, usize>,
    linetypes: Vec<LineTypeSpec>,
    dimension_styles: Vec<Style>,
    text_styles: Vec<TextStyleSpec>,
    layouts: Vec<Sheet>,
    deferred: Vec<Value>,
    operations: Vec<Value>,
    font_file: Option<String>,
    bigfont_file: Option<String>,
    dimension_height: Option<f64>,
    wipeout_frame: Option<i16>,
    obstacles: Vec<[f64; 4]>,
    obstacle_segments: Vec<[f64; 4]>,
    decode_ctx: std::sync::Arc<DocDecodeCtx>,
    pub(crate) immediate_count: usize,
}

impl NativeDrawingBuilder {
    pub(crate) fn new(opts: &Map<String, Value>) -> Result<Self, String> {
        let units = opts
            .get("units")
            .and_then(Value::as_str)
            .unwrap_or("mm")
            .to_owned();
        let max_entities = opts
            .get("max_entities")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let max_budget = opts
            .get("max_geometry_budget")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let (ent_cap, geom_budget) = parse_drawing_limits(max_entities, max_budget)?;
        let mut doc = CadDocument::with_version(DxfVersion::AC1027);
        doc.header.insertion_units = insertion_units_code(&units)?;
        doc.header.measurement = if matches!(units.as_str(), "in" | "ft") {
            0
        } else {
            1
        };
        if let Some(mode) = opts.get("point_display_mode").and_then(Value::as_i64) {
            let mode = mode as i16;
            if !matches!(mode, 0..=4 | 32..=36 | 64..=68 | 96..=100) {
                return Err("invalid point_display_mode ($PDMODE)".into());
            }
            doc.header.point_display_mode = mode;
        }
        if let Some(size) = opts.get("point_display_size").and_then(Value::as_f64) {
            if !size.is_finite() {
                return Err("point_display_size ($PDSIZE) must be finite".into());
            }
            doc.header.point_display_size = size;
        }
        let wipeout_frame = match opts.get("wipeout_frame").and_then(Value::as_i64) {
            Some(m) if matches!(m, 0..=2) => Some(m as i16),
            Some(_) => {
                return Err(
                    "wipeout_frame must be 0 (hidden), 1 (show & plot), or 2 (show only)".into(),
                )
            }
            None => None,
        };
        let decode_ctx = DocDecodeCtx::from_doc(&doc, None);
        Ok(Self {
            units,
            max_entities: ent_cap,
            max_geometry_budget: geom_budget,
            doc,
            batch: Batch::with_limits(ent_cap, geom_budget),
            layer_count: 0,
            block_count: 0,
            block_entity_count: 0,
            block_depths: HashMap::new(),
            linetypes: Vec::new(),
            dimension_styles: Vec::new(),
            text_styles: Vec::new(),
            layouts: Vec::new(),
            deferred: Vec::new(),
            operations: Vec::new(),
            font_file: opts.get("font_file").and_then(Value::as_str).map(str::to_owned),
            bigfont_file: opts
                .get("bigfont_file")
                .or_else(|| opts.get("big_font_file"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            dimension_height: opts.get("dimension_height").and_then(Value::as_f64),
            wipeout_frame,
            obstacles: Vec::new(),
            obstacle_segments: Vec::new(),
            decode_ctx,
            immediate_count: 0,
        })
    }

    pub(crate) fn configure(&mut self, opts: &Map<String, Value>) -> Result<(), String> {
        if let Some(arr) = opts.get("linetypes") {
            let specs: Vec<LineTypeSpec> =
                Deserialize::deserialize(arr).map_err(|e| format!("linetypes: {e}"))?;
            properties::linetypes(&mut self.doc, specs)?;
        }
        if let Some(arr) = opts.get("dimension_styles") {
            let specs: Vec<Style> =
                Deserialize::deserialize(arr).map_err(|e| format!("dimension_styles: {e}"))?;
            if self.dimension_styles.len().saturating_add(specs.len()) > 128 {
                return Err("maximum 128 dimension styles".into());
            }
            self.dimension_styles.extend(specs);
        }
        if let Some(arr) = opts.get("text_styles") {
            let specs: Vec<TextStyleSpec> =
                Deserialize::deserialize(arr).map_err(|e| format!("text_styles: {e}"))?;
            if self.text_styles.len().saturating_add(specs.len()) > 128 {
                return Err("maximum 128 text styles".into());
            }
            register_text_styles(&mut self.doc, &specs)?;
            self.text_styles.extend(specs);
        }
        if let Some(arr) = opts.get("layouts") {
            let specs: Vec<Sheet> =
                Deserialize::deserialize(arr).map_err(|e| format!("layouts: {e}"))?;
            let vp_cnt: usize = self
                .layouts
                .iter()
                .chain(specs.iter())
                .map(|s| s.viewports.len())
                .sum();
            if self.layouts.len().saturating_add(specs.len()) > 64 || vp_cnt > 256 {
                return Err("maximum 64 layouts and 256 viewports".into());
            }
            self.layouts.extend(specs);
        }
        if let Some(f) = opts.get("font_file").and_then(Value::as_str) {
            self.font_file = Some(f.to_owned());
        }
        if let Some(bf) = opts
            .get("bigfont_file")
            .or_else(|| opts.get("big_font_file"))
            .and_then(Value::as_str)
        {
            self.bigfont_file = Some(bf.to_owned());
        }
        if let Some(h) = opts.get("dimension_height").and_then(Value::as_f64) {
            self.dimension_height = Some(h);
        }
        Ok(())
    }

    pub(crate) fn ensure_layer(&mut self, name: &str) -> Result<(), String> {
        if name.is_empty() || name == "0" || self.doc.layers.contains(name) {
            return Ok(());
        }
        if !valid_name(name) {
            return Err(format!("invalid layer '{name}'"));
        }
        if self.layer_count >= 1024 {
            return Err("maximum 1024 layers".into());
        }
        let mut l = Layer::with_color(name.to_owned(), Color::from_index(7));
        l.handle = self.doc.allocate_handle();
        self.doc.layers.add(l).map_err(|e| e.to_string())?;
        self.layer_count += 1;
        Ok(())
    }

    pub(crate) fn define_layer(&mut self, spec: &Value) -> Result<(), String> {
        let layer: LayerSpec =
            Deserialize::deserialize(spec).map_err(|e| format!("layer: {e}"))?;
        if !valid_name(&layer.name) || layer.color == 0 {
            return Err(format!(
                "invalid layer '{}' (color must be 1..255)",
                layer.name
            ));
        }
        if self.doc.layers.contains(&layer.name) {
            if let Some(existing) = self.doc.layers.get_mut(&layer.name) {
                existing.color = Color::from_index(layer.color.into());
                if let Some(w) = layer.lineweight {
                    existing.line_weight = w.native()?;
                }
                if let Some(plot) = layer.plot {
                    existing.is_plottable = plot;
                }
            }
            if let Some(name) = layer.linetype {
                let lt = properties::line_type(&self.doc, &name)?;
                if let Some(existing) = self.doc.layers.get_mut(&layer.name) {
                    existing.line_type = lt;
                }
            }
            return Ok(());
        }
        if self.layer_count >= 1024 {
            return Err("maximum 1024 layers".into());
        }
        let mut l = Layer::with_color(layer.name, Color::from_index(layer.color.into()));
        if let Some(w) = layer.lineweight {
            l.line_weight = w.native()?;
        }
        if let Some(name) = layer.linetype {
            l.line_type = properties::line_type(&self.doc, &name)?;
        }
        if let Some(plot) = layer.plot {
            l.is_plottable = plot;
        }
        l.handle = self.doc.allocate_handle();
        self.doc.layers.add(l).map_err(|e| e.to_string())?;
        self.layer_count += 1;
        Ok(())
    }

    pub(crate) fn define_block(&mut self, spec: &Value) -> Result<(), String> {
        let block: Block = Deserialize::deserialize(spec).map_err(|e| format!("block: {e}"))?;
        if self.block_count >= 1024 {
            return Err("maximum 1024 blocks".into());
        }
        if !valid_name(&block.name)
            || self.doc.block_records.contains(&block.name)
            || block.entities.is_empty()
        {
            return Err(format!("invalid, empty or duplicate block {}", block.name));
        }
        let mut tags = HashSet::new();
        let mut depth = 1;
        let mut cost = 0usize;
        for item in &block.entities {
            if let Shape::Attdef { tag, .. } = &item.shape {
                if !tags.insert(tag.to_uppercase()) {
                    return Err(format!("duplicate attribute tag {tag}"));
                }
            }
            let units = if let Shape::Insert { block: child, .. } = &item.shape {
                let key = child.to_lowercase();
                let child_depth = self
                    .block_depths
                    .get(&key)
                    .ok_or_else(|| format!("expected earlier block definition {child}"))?;
                depth = depth.max(1 + child_depth);
                self.batch.costs[&key].saturating_add(1)
            } else {
                document::weight(item)
            };
            cost = cost.saturating_add(units);
            if cost > self.max_geometry_budget
                || cad_kernel::check_block_expand(depth.saturating_sub(1), &block.name, &[])
                    != cad_kernel::BlockExpandGuard::Allow
            {
                return Err("nested block exceeds geometry budget or depth".into());
            }
        }
        if self
            .immediate_count
            .saturating_add(self.deferred.len())
            .saturating_add(self.block_entity_count)
            .saturating_add(block.entities.len())
            > self.max_entities
        {
            return Err(format!(
                "drawing exceeds max_entities ({})",
                self.max_entities
            ));
        }
        let owner = block_record(&mut self.doc, &block.name, false)?;
        if let Some(bp) = block.base_point {
            if !bp[0].is_finite() || !bp[1].is_finite() {
                return Err(format!("block {} base_point must be finite", block.name));
            }
            self.doc
                .block_records
                .get_mut(&block.name)
                .ok_or("missing block")?
                .base_point = point(bp);
        }
        if !tags.is_empty() {
            self.doc
                .block_records
                .get_mut(&block.name)
                .ok_or("missing block")?
                .flags
                .has_attributes = true;
        }
        let block_ent_added = block.entities.len();
        for (i, item) in block.entities.into_iter().enumerate() {
            if let Some(ref ly) = item.layer {
                self.ensure_layer(ly)?;
            }
            let dim = if matches!(item.shape, Shape::Dimension { .. }) {
                self.batch.dimension_index(&self.doc)?
            } else {
                0
            };
            entities::add_item(&mut self.doc, item, Some(owner), dim)
                .map_err(|e| format!("block {} entities[{i}]: {e}", block.name))?;
        }
        self.block_depths.insert(block.name.to_lowercase(), depth);
        self.batch.costs.insert(block.name.to_lowercase(), cost);
        self.block_entity_count = self
            .block_entity_count
            .saturating_add(block_ent_added);
        self.block_count += 1;
        Ok(())
    }

    pub(crate) fn push_chunk(&mut self, items: Vec<Value>) -> Result<usize, String> {
        let t0 = std::time::Instant::now();
        let chunk_len = items.len();
        for mut raw in items {
            super::field_aliases::normalize(&mut raw);
            if let Some(ly) = raw
                .as_object()
                .and_then(|o| o.get("layer"))
                .and_then(Value::as_str)
            {
                self.ensure_layer(ly)?;
            }
            let deferred_insert = raw
                .as_object()
                .is_some_and(|o| {
                    o.get("type").and_then(Value::as_str) == Some("insert")
                        && o.get("block")
                            .and_then(Value::as_str)
                            .is_none_or(|b| !self.batch.costs.contains_key(&b.to_lowercase()))
                });
            if is_deferred_raw(&raw) || deferred_insert {
                if self
                    .immediate_count
                    .saturating_add(self.deferred.len())
                    .saturating_add(self.block_entity_count)
                    .saturating_add(1)
                    > self.max_entities
                {
                    return Err(format!(
                        "drawing exceeds max_entities ({})",
                        self.max_entities
                    ));
                }
                self.deferred.push(raw);
                continue;
            }
            let item: Item =
                serde_json::from_value(raw).map_err(|e| format!("entity: {e}"))?;
            let weight = match &item.shape {
                Shape::Insert { block, .. } => self
                    .batch
                    .costs
                    .get(&block.to_lowercase())
                    .copied()
                    .unwrap_or(1),
                _ => document::weight(&item),
            };
            let kind = item_kind_label(&item).to_owned();
            let idx = self.immediate_count;
            if idx
                .saturating_add(self.deferred.len())
                .saturating_add(self.block_entity_count)
                .saturating_add(1)
                > self.max_entities
            {
                return Err(format!(
                    "drawing exceeds max_entities ({})",
                    self.max_entities
                ));
            }
            self.batch.reserve(1, weight)?;
            let h = entities::add_item(&mut self.doc, item, None, 0)
                .map_err(|e| format!("entities[{idx}]: {e}"))?;
            self.record_entity_obstacles(h);
            self.batch.record_immediate(idx, kind, h);
            self.immediate_count += 1;
        }
        if crate::cad_trace::is_enabled() {
            crate::cad_trace::emit(
                "draw.session.chunk",
                json!({
                    "chunk_size": chunk_len,
                    "immediate_count": self.immediate_count,
                    "deferred_count": self.deferred.len(),
                    "obstacles_count": self.obstacles.len(),
                    "elapsed_us": t0.elapsed().as_micros() as u64,
                }),
            );
        }
        Ok(self.entity_count())
    }

    pub(crate) fn push_ops(&mut self, ops: Vec<Value>) -> Result<usize, String> {
        if self.operations.len().saturating_add(ops.len()) > 10_000 {
            return Err("maximum 10000 drawing operations".into());
        }
        self.operations.extend(ops);
        Ok(self.operations.len())
    }

    pub(crate) fn entity_count(&self) -> usize {
        self.immediate_count.saturating_add(self.deferred.len())
    }

    pub(crate) fn obstacles(&self) -> &[[f64; 4]] {
        &self.obstacles
    }

    pub(crate) fn obstacle_segments(&self) -> &[[f64; 4]] {
        &self.obstacle_segments
    }

    fn record_entity_obstacles(&mut self, h: Handle) {
        let Some(ent) = self.doc.get_entity(h) else {
            return;
        };
        match ent {
            EntityType::Line(ln) => {
                if self.obstacle_segments.len() < MAX_OBSTACLES
                    && ln.start.x.is_finite()
                    && ln.start.y.is_finite()
                    && ln.end.x.is_finite()
                    && ln.end.y.is_finite()
                {
                    self.obstacle_segments
                        .push([ln.start.x, ln.start.y, ln.end.x, ln.end.y]);
                }
            }
            EntityType::LwPolyline(pl) => {
                let n = pl.vertices.len();
                let edge_count = if pl.is_closed && n >= 2 { n } else { n.saturating_sub(1) };
                for i in 0..edge_count {
                    if self.obstacle_segments.len() >= MAX_OBSTACLES {
                        break;
                    }
                    let a = pl.vertices[i].location;
                    let b = pl.vertices[(i + 1) % n].location;
                    if a.x.is_finite() && a.y.is_finite() && b.x.is_finite() && b.y.is_finite() {
                        self.obstacle_segments.push([a.x, a.y, b.x, b.y]);
                    }
                }
            }
            other if cad_kernel::is_insert(other) => {
                if self.obstacles.len() >= MAX_OBSTACLES {
                    return;
                }
                let Some(ins) = cad_kernel::as_insert(other) else {
                    return;
                };
                let mut ctx = ExtentsCtx::new(&self.doc, &self.decode_ctx, None);
                let mut acc = BlockExtent::default();
                if expand_insert_extents(ins, &Mat4::IDENTITY, &mut ctx, &mut acc, 0).is_ok() {
                    if let Some(b) = acc.bbox {
                        self.obstacles.push(b);
                    }
                }
            }
            _ => {
                if self.obstacles.len() < MAX_OBSTACLES {
                    if let Some((x0, y0, x1, y1)) =
                        leaf_extent(&self.doc, ent, &Mat4::IDENTITY, true, &self.decode_ctx)
                    {
                        self.obstacles.push([x0, y0, x1, y1]);
                    }
                }
            }
        }
    }

    fn init_standard_dim_style(&mut self) -> Result<(), String> {
        let explicit = self.dimension_height.is_some();
        let h = self
            .dimension_height
            .unwrap_or_else(|| infer_dimension_height(&self.deferred));
        if crate::cad_trace::is_enabled() {
            crate::cad_trace::emit(
                "draw.session.dim_style",
                json!({
                    "dimension_height": h,
                    "explicit": explicit,
                    "deferred_count": self.deferred.len(),
                }),
            );
        }
        let style = self
            .doc
            .dim_styles
            .get_mut("Standard")
            .ok_or("missing Standard dimension style")?;
        style.dimtxt = positive(h, "dimension_height")?;
        style.dimzin = 10;
        style.dimdec = 3;
        style.dimadec = style.dimdec;
        style.dimasz = h * 0.7;
        style.dimexe = h * 0.5;
        style.dimexo = h * 0.25;
        style.dimgap = 0.0;
        Ok(())
    }

    pub(crate) fn save(mut self, out: &str, opts: Option<&Map<String, Value>>) -> Result<Value, String> {
        let t_save = std::time::Instant::now();
        let (target, format) = super::new_target(out)?;
        if self.entity_count() == 0 && self.operations.is_empty() {
            return Err("InvalidArgs: need at least one model entity".into());
        }
        let est_bytes = self.entity_count().saturating_mul(256).saturating_mul(2);
        let _mem_lease = cad_runtime::memory_budget::reserve("native drawing save", est_bytes)?;
        self.init_standard_dim_style()?;
        let dim_styles = std::mem::take(&mut self.dimension_styles);
        let dim_styles_created = dim_styles.len();
        dimensions::styles(&mut self.doc, dim_styles)?;
        if !self.linetypes.is_empty() {
            let lts = std::mem::take(&mut self.linetypes);
            properties::linetypes(&mut self.doc, lts)?;
        }
        let deferred = std::mem::take(&mut self.deferred);
        let base_idx = self.immediate_count;
        for (i, item) in deferred.into_iter().enumerate() {
            crate::cache_version::check_cancelled()?;
            self.batch
                .add(&mut self.doc, item, base_idx + i)
                .map_err(|e| format!("entities[{}]: {e}", base_idx + i))?;
        }
        let ops = std::mem::take(&mut self.operations);
        if !ops.is_empty() {
            self.batch.run(&mut self.doc, ops, false)?;
        }
        let text_styles = std::mem::take(&mut self.text_styles);
        apply_text_styles(
            &mut self.doc,
            self.font_file.as_deref(),
            self.bigfont_file.as_deref(),
            text_styles,
        )?;
        let t_ext = std::time::Instant::now();
        let [x0, y0, x1, y1] = fast_model_extents(&self.doc)?;
        let extents_us = t_ext.elapsed().as_micros() as u64;
        if let Some(view) = self.doc.vports.get_mut("*Active") {
            view.view_center = Vector2::new(x0 * 0.5 + x1 * 0.5, y0 * 0.5 + y1 * 0.5);
            let span = (x1 - x0).max(y1 - y0);
            if span > 0.0 {
                view.view_height = span * 1.12;
            }
        }
        self.doc.header.model_space_extents_min = point([x0, y0]);
        self.doc.header.model_space_extents_max = point([x1, y1]);
        if let Some(frame_mode) = self.wipeout_frame {
            self.doc.set_wipeout_frame(frame_mode);
        }
        let sheets = std::mem::take(&mut self.layouts);
        let layouts_created = sheets.len();
        let viewports_created: usize = sheets.iter().map(|l| l.viewports.len()).sum();
        layouts::create(&mut self.doc, sheets)?;

        let published = super::publish_created(target, &format, &self.doc, &self.batch)?;
        if crate::cad_trace::is_enabled() {
            let out_short = crate::cad_trace::compact_path(out);
            crate::cad_trace::emit(
                "draw.session.finalize",
                json!({
                    "out": out_short,
                    "format": format,
                    "entities_created": self.batch.created_count(),
                    "blocks_created": self.block_count,
                    "layers_created": self.layer_count,
                    "max_entities": self.max_entities,
                    "max_geometry_budget": self.max_geometry_budget,
                    "extents_us": extents_us,
                    "publish_us": published.publish_us,
                    "total_us": t_save.elapsed().as_micros() as u64,
                }),
            );
            crate::cad_trace::record_step(
                "draw.save",
                &format!("ents={},blk={}", self.batch.created_count(), self.block_count),
                &format!("{out_short} rb=ok"),
            );
        }
        let include_entities = opts
            .and_then(|o| o.get("include_entities"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let include_changes = opts
            .and_then(|o| o.get("include_changes"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let created_count = self.batch.created_count();
        let mut result = json!({
            "ok": true,
            "mode": "create",
            "out_path": out,
            "format": format,
            "units": self.units,
            "entities_created": created_count,
            "blocks_created": self.block_count,
            "layers_created": self.layer_count,
            "dimension_styles_created": dim_styles_created,
            "layouts_created": layouts_created,
            "viewports_created": viewports_created,
            "readback_verified": true,
            "snapshot_version": published.version,
            "bbox": published.bbox,
            "write_diagnostics": published.diagnostics,
            "changes_count": self.batch.changes.len(),
            "executed": true,
        });
        if include_entities && created_count <= MAX_RETURN_ENTITIES {
            result["entities"] = self.batch.entities(&self.doc);
        } else {
            result["entities_omitted"] = json!(true);
            result["sample_handles"] = json!(self.batch.sample_handles(MAX_SAMPLE_HANDLES));
        }
        if include_changes && self.batch.changes.len() <= MAX_RETURN_ENTITIES {
            result["changes"] = Value::Array(self.batch.changes);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_extents_matches_geometry_without_rtrees() {
        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        b.push_chunk(vec![
            json!({"type": "line", "from": [0.0, 0.0], "to": [100.0, 50.0]}),
            json!({"type": "circle", "center": [200.0, 100.0], "radius": 25.0}),
        ])
        .unwrap();
        let ext = fast_model_extents(&b.doc).unwrap();
        assert!((ext[0] - 0.0).abs() < 1e-6);
        assert!((ext[1] - 0.0).abs() < 1e-6);
        assert!((ext[2] - 225.0).abs() < 1e-6);
        assert!((ext[3] - 125.0).abs() < 1e-6);
    }

    #[test]
    fn streamed_save_includes_dimension_graphics_in_header_and_view() {
        let spec = json!({
            "units": "mm", "dimension_height": 168,
            "entities": [
                {"type": "line", "id": "L", "from": [0, 0], "to": [10000, 0]},
                {"type": "dimension", "id": "D", "axis": "x", "from": [0, 0], "to": [10000, 0], "offset": 740}
            ]
        });
        let dir = tempfile::tempdir().unwrap();
        let ordinary = dir.path().join("ordinary.dxf");
        let streamed = dir.path().join("streamed.dxf");
        let expected = super::super::create(&spec, &ordinary.to_string_lossy()).unwrap();
        let mut b = NativeDrawingBuilder::new(spec.as_object().unwrap()).unwrap();
        b.push_chunk(spec["entities"].as_array().unwrap().clone()).unwrap();
        let actual = b.save(&streamed.to_string_lossy(), None).unwrap();
        assert_eq!(actual["bbox"], expected["bbox"]);
        let read = acadrust::DxfReader::from_file(&streamed).unwrap().read().unwrap();
        let top = read.header.model_space_extents_max.y;
        assert!(top > 740.0);
        assert_eq!(top, document::model_extents(&read).unwrap()[3]);
        assert_eq!(read.vports.get("*Active").unwrap().view_center.y, top * 0.5);
    }

    #[test]
    fn nested_rotated_dimension_array_projects_points_before_extrema() {
        let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
        b.define_block(&json!({"name": "MEASURED", "entities": [
            {"type": "dimension", "axis": "x", "from": [0, 0], "to": [100, 0],
             "offset": 10, "text_middle_point": [50, 80]}
        ]})).unwrap();
        b.define_block(&json!({"name": "PARENT", "entities": [
            {"type": "insert", "block": "MEASURED", "at": [10, 20]}
        ]})).unwrap();
        b.push_chunk(vec![json!({
            "type": "insert", "block": "PARENT", "at": [100, 200], "rotation_deg": 35
        })]).unwrap();
        assert_eq!(b.obstacles(), &[document::model_extents(&b.doc).unwrap()]);
        let h = b.doc.block_records.get("*Model_Space").unwrap().entity_handles[0];
        let insert = cad_kernel::expander::as_insert_mut(b.doc.get_entity_mut(h).unwrap()).unwrap();
        insert.row_count = 3;
        insert.column_count = 4;
        insert.row_spacing = -120.0;
        insert.column_spacing = 200.0;
        assert_eq!(fast_model_extents(&b.doc).unwrap(), document::model_extents(&b.doc).unwrap());
    }

    #[test]
    fn push_chunk_accepts_field_aliases() {
        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        b.push_chunk(vec![
            json!({"type": "line", "start": [0.0, 0.0], "end": [100.0, 50.0]}),
            json!({"type": "dimension", "axis": "x", "start": [0.0, 0.0], "end": [240.0, 0.0], "offset": 20.0}),
        ])
        .unwrap();
        // The line is written at once; the dimension is deferred and sets the default height.
        assert_eq!((b.immediate_count, b.deferred.len()), (1, 1));
        assert_eq!(infer_dimension_height(&b.deferred), 10.0);
    }

    #[test]
    fn opt_in_max_entities_validates_bounds_and_summary_return() {
        assert_eq!(
            parse_drawing_limits(None, None).unwrap(),
            (super::super::MAX_DRAWING_ENTITIES, DEFAULT_GEOM_BUDGET)
        );
        assert_eq!(
            parse_drawing_limits(Some(500_000), None).unwrap(),
            (500_000, 5_000_000)
        );
        assert!(parse_drawing_limits(Some(500_001), None).is_err());

        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        b.push_chunk(vec![
            json!({"type": "dimension", "mode": "linear", "axis": "x", "from": [0.0, 0.0], "to": [600.0, 0.0], "offset": 40.0}),
            json!({"type": "dimension", "mode": "linear", "axis": "x", "from": [0.0, 0.0], "to": [240.0, 0.0], "offset": 20.0}),
            json!({"type": "line", "from": [0.0, 0.0], "to": [600.0, 0.0]}),
        ])
        .unwrap();
        let td = tempfile::tempdir().unwrap();
        let out = td.path().join("native.dxf");
        let res = b.save(&out.to_string_lossy(), None).unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["entities_created"], 3);
        assert_eq!(res["readback_verified"], true);
        assert_eq!(res["entities_omitted"], true);
    }

    #[test]
    fn define_block_counts_against_max_entities() {
        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        opts.insert("max_entities".into(), json!(3));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        b.define_block(&json!({
            "name": "B1",
            "entities": [
                {"type": "line", "from": [0.0, 0.0], "to": [1.0, 0.0]},
                {"type": "line", "from": [0.0, 1.0], "to": [1.0, 1.0]}
            ]
        }))
        .unwrap();
        let err = b
            .define_block(&json!({
                "name": "B2",
                "entities": [
                    {"type": "line", "from": [0.0, 2.0], "to": [1.0, 2.0]},
                    {"type": "line", "from": [0.0, 3.0], "to": [1.0, 3.0]}
                ]
            }))
            .unwrap_err();
        assert!(err.contains("max_entities"), "unexpected err: {err}");
    }

    #[test]
    fn fast_extents_memoizes_nested_rotated_and_minsert_blocks() {
        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        b.define_block(&json!({
            "name": "UNIT_BAR",
            "entities": [{"type": "line", "from": [0.0, 0.0], "to": [10.0, 0.0]}]
        }))
        .unwrap();
        b.push_chunk(vec![
            json!({"type": "insert", "block": "UNIT_BAR", "at": [100.0, 0.0], "rotation_deg": 90.0}),
            json!({"type": "insert", "block": "UNIT_BAR", "at": [0.0, 50.0]}),
            json!({"type": "insert", "block": "UNIT_BAR", "at": [0.0, 0.0]}),
        ])
        .unwrap();
        let ms_handles = b.doc.block_records.get("*Model_Space").unwrap().entity_handles.clone();
        let mut insert_idx = 0usize;
        for h in ms_handles {
            if let Some(EntityType::Insert(ins)) = b.doc.get_entity_mut(h) {
                insert_idx += 1;
                if insert_idx == 2 {
                    ins.row_count = 2;
                    ins.row_spacing = 20.0;
                } else if insert_idx == 3 {
                    ins.column_count = 3;
                    ins.column_spacing = 15.0;
                }
            }
        }
        let ext = fast_model_extents(&b.doc).unwrap();
        assert!((ext[0] - 0.0).abs() < 1e-6, "xmin={}", ext[0]);
        assert!((ext[1] - 0.0).abs() < 1e-6, "ymin={}", ext[1]);
        assert!((ext[2] - 100.0).abs() < 1e-6, "xmax={}", ext[2]);
        assert!((ext[3] - 70.0).abs() < 1e-6, "ymax={}", ext[3]);
    }

    /// One full-size MINSERT grid (200 x 200 cells) of a block holding `lines` lines.
    fn dense_minsert_extents(lines: usize) -> Result<[f64; 4], String> {
        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        let bars: Vec<Value> = (0..lines)
            .map(|_| json!({"type": "line", "from": [0.0, 0.0], "to": [1.0, 0.5]}))
            .collect();
        b.define_block(&json!({ "name": "DENSE", "entities": bars })).unwrap();
        b.push_chunk(vec![json!({"type": "insert", "block": "DENSE", "at": [0.0, 0.0]})])
            .unwrap();
        let handles = b.doc.block_records.get("*Model_Space").unwrap().entity_handles.clone();
        for h in handles {
            if let Some(EntityType::Insert(ins)) = b.doc.get_entity_mut(h) {
                (ins.row_count, ins.column_count) =
                    (cad_kernel::MAX_MINSERT_DIM, cad_kernel::MAX_MINSERT_DIM);
                (ins.row_spacing, ins.column_spacing) = (2.0, 2.0);
            }
        }
        fast_model_extents(&b.doc)
    }

    #[test]
    fn extents_share_the_kernel_expansion_ceiling_373() {
        // 60 * 40,000 = 2.4M: above the former 2M cap, below the kernel's 4M.
        let ext = dense_minsert_extents(60).unwrap();
        for (got, want) in ext.into_iter().zip([0.0, 0.0, 399.0, 398.5]) {
            assert!((got - want).abs() < 1e-6, "{ext:?}");
        }
        // 110 * 40,000 = 4.4M stays refused.
        let err = dense_minsert_extents(110).unwrap_err();
        assert!(err.contains("extents walk exceeded"), "unexpected err: {err}");
    }
}
