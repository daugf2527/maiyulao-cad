//! Pure-Rust in-process geometry extraction, dimension override analysis,
//! insert attribute extraction, segment flattening, duplicate-segment clustering,
//! exact point-in-polygon testing, and protected-geometry conservation verification.

use crate::decode_ctx::DocDecodeCtx;
use crate::scene_ir::{NormalizedScene, SceneEntity};
use acadrust::{CadDocument, EntityType};
use rstar::primitives::GeomWithData;
use rstar::{RTree, AABB};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone)]
pub(super) struct FlatSegment {
    pub handle: String,
    pub layer: String,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub length: f64,
}

impl FlatSegment {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "handle": self.handle,
            "layer": self.layer,
            "x1": self.x1,
            "y1": self.y1,
            "x2": self.x2,
            "y2": self.y2,
            "length": self.length,
        })
    }
}

pub(super) fn parse_numeric_dim_text(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "<>" {
        return None;
    }
    let cleaned = trimmed
        .replace("%%c", "")
        .replace("%%C", "")
        .replace("%%d", "")
        .replace("%%D", "")
        .replace("%%p", "")
        .replace("%%P", "");
    let s = cleaned.trim();
    let s = s.trim_start_matches(|c: char| {
        matches!(c, 'R' | 'r' | 'D' | 'd' | 'M' | 'm' | '\u{00D8}' | '\u{00F8}' | '\u{03A6}' | '\u{03C6}' | '\u{2300}')
            || c.is_whitespace()
    });
    // Extract the leading numeric token (optional sign, digits, optional decimal).
    let mut end = 0usize;
    let mut saw_digit = false;
    let mut saw_dot = false;
    for (idx, ch) in s.char_indices() {
        if idx == 0 && (ch == '+' || ch == '-') {
            end = idx + ch.len_utf8();
        } else if ch.is_ascii_digit() {
            saw_digit = true;
            end = idx + ch.len_utf8();
        } else if ch == '.' && !saw_dot {
            saw_dot = true;
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if !saw_digit {
        return None;
    }
    let tail = s[end..].trim();
    // Accept empty tail or standard unit suffixes only (reject compound prose like "3x100").
    let valid_tail = tail.is_empty()
        || matches!(
            tail.to_ascii_lowercase().as_str(),
            "mm" | "cm" | "m" | "in" | "ft" | "\"" | "'" | "\u{00B0}" | "deg"
        );
    if !valid_tail {
        return None;
    }
    s[..end].parse::<f64>().ok().filter(|v| v.is_finite())
}

/// A top-level entity as the active layout shows it: drawn in the layout itself, or a
/// model-space entity seen through one of the sheet's viewports. `viewport_space` is set only
/// for viewport-projected model rows (e.g. `"Layout2:VP2"`). `bbox` is its extent in the
/// layout's scene, so every placement of one layout shares one coordinate system.
pub(super) struct LayoutPlacement<'a> {
    pub entity: &'a EntityType,
    pub viewport_space: Option<String>,
    pub bbox: Option<[f64; 4]>,
}

/// Optional filters for [`extract_inserts`].
pub(super) struct InsertFilter<'a> {
    pub block: Option<&'a str>,
    pub layers: &'a HashSet<String>,
    pub include_hidden: bool,
}

fn layout_space_kind(scene: &NormalizedScene) -> &'static str {
    if scene.is_model_space {
        "model"
    } else {
        "paper"
    }
}

fn stamp_placement(row: &mut Value, scene: &NormalizedScene, viewport_space: Option<&str>) {
    if let Some(obj) = row.as_object_mut() {
        obj.insert("space".into(), json!(layout_space_kind(scene)));
        obj.insert("active_layout".into(), json!(scene.active_layout));
        if let Some(vp) = viewport_space {
            obj.insert("viewport_space".into(), json!(vp));
        }
    }
}

/// The placements of the active layout, in the order `doc.entities()` lists them: its own
/// top-level entities (`own`, in draw order), then on a sheet each model-space top-level entity
/// once per viewport whose scene shows it. A scene row matches only by the handle of a host
/// top-level entity, so entities inside block definitions (a dimension's arrowheads, an INSERT
/// nested in a block), entities of other layouts, and XREF rows never become placements, and a
/// model entity no viewport shows stays off the sheet.
///
/// `scene_rows` yields `(source_document_id, handle, space, bbox)` for the scene rows of the
/// entity kind being listed; rows of one handle in one space (MINSERT cells) merge into one
/// extent.
pub(super) fn layout_placements<'a, 's>(
    doc: &'a CadDocument,
    own: &[&'a EntityType],
    scene: &NormalizedScene,
    scene_rows: impl Iterator<Item = (usize, u64, &'s str, [f64; 4])>,
) -> Vec<LayoutPlacement<'a>> {
    let own_handles: HashSet<u64> = own.iter().map(|e| e.common().handle.value()).collect();
    let model_by_handle: HashMap<u64, &'a EntityType> = if scene.is_model_space {
        HashMap::new()
    } else {
        crate::model_block_handle(doc)
            .map(|bh| {
                crate::layout_entities(doc, bh)
                    .into_iter()
                    .map(|e| (e.common().handle.value(), e))
                    .collect()
            })
            .unwrap_or_default()
    };

    let mut own_extent: HashMap<u64, [f64; 4]> = HashMap::new();
    let mut seen_through_viewports: Vec<(u64, String, [f64; 4])> = Vec::new();
    let mut viewport_slot: HashMap<(u64, &'s str), usize> = HashMap::new();
    for (source_document_id, handle, space, bbox) in scene_rows {
        if source_document_id != 0 {
            continue;
        }
        if own_handles.contains(&handle) {
            own_extent
                .entry(handle)
                .and_modify(|b| *b = union_bbox(*b, bbox))
                .or_insert(bbox);
        } else if model_by_handle.contains_key(&handle) {
            match viewport_slot.get(&(handle, space)) {
                Some(&slot) => {
                    let row = &mut seen_through_viewports[slot];
                    row.2 = union_bbox(row.2, bbox);
                }
                None => {
                    viewport_slot.insert((handle, space), seen_through_viewports.len());
                    seen_through_viewports.push((handle, space.to_owned(), bbox));
                }
            }
        }
    }

    let mut out = Vec::with_capacity(own.len() + seen_through_viewports.len());
    for &entity in own {
        let bbox = own_extent.remove(&entity.common().handle.value());
        out.push(LayoutPlacement { entity, viewport_space: None, bbox });
    }
    for (handle, space, bbox) in seen_through_viewports {
        if let Some(&entity) = model_by_handle.get(&handle) {
            out.push(LayoutPlacement {
                entity,
                viewport_space: Some(space),
                bbox: Some(bbox),
            });
        }
    }
    out
}

fn union_bbox(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// The dimensions the active layout shows, one row per placement (see [`layout_placements`]).
pub(super) fn extract_dimensions(
    doc: &CadDocument,
    placements: &[LayoutPlacement<'_>],
    scene: &NormalizedScene,
    layer_filter: &HashSet<String>,
    include_hidden: bool,
) -> Vec<Value> {
    let mut out = Vec::new();
    for placement in placements {
        let e = placement.entity;
        let EntityType::Dimension(d) = e else {
            continue;
        };
        let c = e.common();
        if c.invisible {
            continue;
        }
        let layer_hidden = scene.is_layer_hidden(&c.layer);
        if layer_hidden && !include_hidden {
            continue;
        }
        if !layer_filter.is_empty() && !layer_filter.contains(&c.layer.to_ascii_lowercase()) {
            continue;
        }
        let eff = crate::dimensions_scale::effective_dim(doc, d, 1.0);
        let actual = if eff.measured_cad.is_finite() {
            eff.measured_cad
        } else {
            let m = d.measurement();
            if m.is_finite() { m } else { 0.0 }
        };
        let raw_override = d.base().text.trim();
        // `<>` is the measured value, so text such as `<>mm` or `\A1;<>` still follows the geometry.
        let is_overridden = eff.is_explicit_override;
        // The value the dimension shows for its geometry, which includes DIMLFAC.
        let expected = if eff.shown_numeric.is_finite() { eff.shown_numeric } else { actual };
        let display_text = if is_overridden || !eff.shown_text.is_empty() {
            eff.shown_text.clone()
        } else {
            crate::dimensions_scale::format_dimension_number(expected)
        };
        let numeric_text = if is_overridden {
            parse_numeric_dim_text(raw_override).or_else(|| parse_numeric_dim_text(&display_text))
        } else {
            Some(expected)
        };
        let mismatch_delta = match (is_overridden, numeric_text) {
            (true, Some(num)) => (num - expected).abs(),
            _ => 0.0,
        };
        let dim_type = match d.as_ref() {
            acadrust::entities::Dimension::Linear(_) => "LINEAR",
            acadrust::entities::Dimension::Aligned(_) => "ALIGNED",
            acadrust::entities::Dimension::Radius(_) => "RADIUS",
            acadrust::entities::Dimension::Diameter(_) => "DIAMETER",
            acadrust::entities::Dimension::Angular2Ln(_)
            | acadrust::entities::Dimension::Angular3Pt(_) => "ANGULAR",
            acadrust::entities::Dimension::Ordinate(_) => "ORDINATE",
            acadrust::entities::Dimension::Arc(_) => "ARC",
            acadrust::entities::Dimension::LargeRadial(_) => "LARGE_RADIAL",
        };
        // Only a dimension of the layout itself can lack a scene row, and its own coordinates
        // are this layout's: a model dimension on a sheet is placed only by a viewport row.
        let bbox = placement.bbox.unwrap_or_else(|| {
            crate::dimension_text_middle_wcs(d).map_or([0.0; 4], |(x, y)| [x, y, x, y])
        });
        let mut row = json!({
            "handle": format!("{:X}", c.handle.value()),
            "type": dim_type,
            "layer": scene.layers.canonical_name(&c.layer),
            "layer_hidden": layer_hidden,
            "display_text": display_text,
            "raw_text": raw_override,
            "numeric_text": numeric_text,
            "actual_measurement": actual,
            "is_overridden": is_overridden,
            "mismatch_delta": mismatch_delta,
            "bbox": bbox,
        });
        stamp_placement(&mut row, scene, placement.viewport_space.as_deref());
        out.push(row);
    }
    out
}

/// The block references the active layout shows, one row per placement (see
/// [`layout_placements`]).
pub(super) fn extract_inserts(
    doc: &CadDocument,
    parent_path: &Path,
    placements: &[LayoutPlacement<'_>],
    scene: &NormalizedScene,
    filter: &InsertFilter<'_>,
) -> Vec<Value> {
    // One filter, so one index, for every placement: each unindexed lookup of an
    // INSERT without an extension dictionary walked every object of the drawing.
    let block = filter.block.map(crate::BlockNameFilter::new);
    collect_inserts(doc, parent_path, placements, scene, filter, block.as_ref())
}

/// [`extract_inserts`] with its block filter, and that filter's one index, built by
/// the caller.
fn collect_inserts(
    doc: &CadDocument,
    parent_path: &Path,
    placements: &[LayoutPlacement<'_>],
    scene: &NormalizedScene,
    filter: &InsertFilter<'_>,
    block: Option<&crate::BlockNameFilter>,
) -> Vec<Value> {
    let decode_ctx = DocDecodeCtx::from_doc(doc, Some(parent_path));
    let mut out = Vec::new();
    for placement in placements {
        let Some(ins) = cad_kernel::as_insert(placement.entity) else {
            continue;
        };
        let c = &ins.common;
        if c.invisible {
            continue;
        }
        let layer_hidden = scene.is_layer_hidden(&c.layer);
        if layer_hidden && !filter.include_hidden {
            continue;
        }
        if !filter.layers.is_empty() && !filter.layers.contains(&c.layer.to_ascii_lowercase()) {
            continue;
        }
        if block.is_some_and(|block| !block.matches(doc, ins)) {
            continue;
        }
        let folded = cad_kernel::fold_insert_attribs(ins.attributes.iter().map(|att| {
            cad_kernel::AttribEntry::new(
                decode_ctx.decode_text(&att.tag, ""),
                decode_ctx.decode_text(&att.value, "").trim(),
                att.common.handle.value(),
            )
        }));
        let x = ins.insert_point.x;
        let y = ins.insert_point.y;
        let bbox = placement.bbox.unwrap_or([x, y, x, y]);
        let mut row = json!({
            "handle": format!("{:X}", c.handle.value()),
            "block": ins.block_name,
            "layer": scene.layers.canonical_name(&c.layer),
            "layer_hidden": layer_hidden,
            "x": x,
            "y": y,
            "scale": [ins.x_scale(), ins.y_scale()],
            "rotation": ins.rotation.to_degrees(),
            "bbox": bbox,
            "attrs": folded.map,
        });
        if !folded.entries.is_empty() {
            row["attrib_entries"] = json!(folded.entries);
        }
        stamp_placement(&mut row, scene, placement.viewport_space.as_deref());
        out.push(row);
    }
    out
}

pub(super) fn extract_segments(
    scene: &NormalizedScene,
    layer_filter: &HashSet<String>,
) -> Vec<FlatSegment> {
    let mut segs = Vec::new();
    for e in &scene.entities {
        if !layer_filter.is_empty() && !layer_filter.contains(&e.layer.to_ascii_lowercase()) {
            continue;
        }
        append_flat_segments(e, &mut segs);
    }
    segs
}

pub(super) fn append_flat_segments(e: &SceneEntity, segs: &mut Vec<FlatSegment>) {
    let kind = e.etype.to_ascii_uppercase();
    if !matches!(kind.as_str(), "LINE" | "LWPOLYLINE" | "POLYLINE" | "POLYLINE2D") {
        return;
    }
    let pts = &e.points;
    for pair in pts.windows(2) {
        segs.extend(FlatSegment::from_points(e, pair[0], pair[1]));
    }
    if e.closed && pts.len() >= 3 {
        segs.extend(FlatSegment::from_points(e, pts[pts.len() - 1], pts[0]));
    }
}

impl FlatSegment {
    pub(super) fn from_points(e: &SceneEntity, p1: [f64; 2], p2: [f64; 2]) -> Option<Self> {
        let len = (p2[0] - p1[0]).hypot(p2[1] - p1[1]);
        if len <= 1e-12 || !len.is_finite() {
            return None;
        }
        Some(Self {
            handle: e.handle_hex.clone(),
            layer: e.layer.clone(),
            x1: p1[0],
            y1: p1[1],
            x2: p2[0],
            y2: p2[1],
            length: len,
        })
    }
}

fn canonical_pair(s: &FlatSegment) -> ([f64; 2], [f64; 2]) {
    let a = [s.x1, s.y1];
    let b = [s.x2, s.y2];
    if a[0] < b[0] || (a[0] == b[0] && a[1] <= b[1]) {
        (a, b)
    } else {
        (b, a)
    }
}

pub(super) fn scene_bbox(scene: &NormalizedScene) -> Option<[f64; 4]> {
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    for e in &scene.entities {
        if e.bbox.iter().all(|v| v.is_finite()) {
            xmin = xmin.min(e.bbox[0]);
            ymin = ymin.min(e.bbox[1]);
            xmax = xmax.max(e.bbox[2]);
            ymax = ymax.max(e.bbox[3]);
        }
    }
    if xmin.is_finite() && ymin.is_finite() && xmax.is_finite() && ymax.is_finite() {
        Some([xmin, ymin, xmax, ymax])
    } else {
        None
    }
}

pub(super) fn find_duplicate_segments(
    segs: &[FlatSegment],
    tol_opt: Option<f64>,
    bbox: Option<[f64; 4]>,
) -> Vec<Value> {
    let diag = bbox
        .map(|b| (b[2] - b[0]).hypot(b[3] - b[1]))
        .filter(|d| d.is_finite() && *d > 0.0)
        .unwrap_or(1000.0);
    let tol = tol_opt
        .filter(|t| t.is_finite() && *t > 0.0)
        .unwrap_or_else(|| (diag * 1e-6).clamp(1e-4, 0.25));

    struct Cluster {
        layer: String,
        p1: [f64; 2],
        p2: [f64; 2],
        length: f64,
        handles: Vec<String>,
    }

    let mut clusters: Vec<Cluster> = Vec::new();
    let mut layer_trees: HashMap<String, RTree<GeomWithData<[f64; 4], usize>>> = HashMap::new();
    let mut layer_low = String::new();
    let clamp_lo = |v: f64| (v - tol).max(-f64::MAX);
    let clamp_hi = |v: f64| (v + tol).min(f64::MAX);

    for s in segs {
        let (p1, p2) = canonical_pair(s);
        layer_low.clear();
        layer_low.push_str(&s.layer);
        layer_low.make_ascii_lowercase();
        let envelope = AABB::from_corners(
            [clamp_lo(p1[0]), clamp_lo(p1[1]), clamp_lo(p2[0]), clamp_lo(p2[1])],
            [clamp_hi(p1[0]), clamp_hi(p1[1]), clamp_hi(p2[0]), clamp_hi(p2[1])],
        );
        let tree = match layer_trees.get_mut(&layer_low) {
            Some(existing) => existing,
            None => layer_trees.entry(layer_low.clone()).or_default(),
        };
        let mut best: Option<usize> = None;
        for entry in tree.locate_in_envelope_intersecting(envelope) {
            let c_idx = entry.data;
            if best.is_some_and(|b| c_idx >= b) {
                continue;
            }
            let c = &clusters[c_idx];
            if (c.p1[0] - p1[0]).abs() > tol
                || (c.p1[1] - p1[1]).abs() > tol
                || (c.p2[0] - p2[0]).abs() > tol
                || (c.p2[1] - p2[1]).abs() > tol
            {
                continue;
            }
            let d1 = (c.p1[0] - p1[0]).hypot(c.p1[1] - p1[1]);
            let d2 = (c.p2[0] - p2[0]).hypot(c.p2[1] - p2[1]);
            if d1 <= tol && d2 <= tol {
                best = Some(c_idx);
            }
        }
        if let Some(c_idx) = best {
            clusters[c_idx].handles.push(s.handle.clone());
        } else {
            let c_idx = clusters.len();
            clusters.push(Cluster {
                layer: s.layer.clone(),
                p1,
                p2,
                length: s.length,
                handles: vec![s.handle.clone()],
            });
            tree.insert(GeomWithData::new([p1[0], p1[1], p2[0], p2[1]], c_idx));
        }
    }

    clusters
        .into_iter()
        .filter(|c| c.handles.len() >= 2)
        .map(|c| {
            json!({
                "layer": c.layer,
                "p1": c.p1,
                "p2": c.p2,
                "length": c.length,
                "count": c.handles.len(),
                "handles": c.handles,
            })
        })
        .collect()
}

/// Exact 2D ray-casting point-in-polygon check (inclusive of boundary within `1e-9`).
pub(super) fn point_in_polygon(px: f64, py: f64, verts: &[[f64; 2]]) -> bool {
    let n = verts.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let xi = verts[i][0];
        let yi = verts[i][1];
        let xj = verts[j][0];
        let yj = verts[j][1];
        // On-segment check
        let dx = xj - xi;
        let dy = yj - yi;
        let len2 = dx * dx + dy * dy;
        if len2 > 0.0 {
            let t = (((px - xi) * dx + (py - yi) * dy) / len2).clamp(0.0, 1.0);
            let proj_x = xi + t * dx;
            let proj_y = yi + t * dy;
            if (px - proj_x).hypot(py - proj_y) <= 1e-9 {
                return true;
            }
        }
        let intersects = ((yi > py) != (yj > py))
            && (px < (xj - xi) * (py - yi) / (yj - yi) + xi);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Most points a row lists unless the caller asks for all of them.
const MAX_ROW_VERTICES: usize = 512;
const FETCH_ALL_VERTICES: &str = "doc.entities({ ...same options, include_points: true }) returns \
every vertex; add offset and limit: 1 to read a single row";

fn insert_vertices(
    map: &mut serde_json::Map<String, Value>,
    e: &SceneEntity,
    include_points: bool,
) {
    if e.points.is_empty() {
        return;
    }
    let loops = e.hatch_loops();
    if include_points || e.points.len() <= MAX_ROW_VERTICES {
        map.insert("vertices".into(), json!(e.points));
        if let Some(loops) = loops {
            map.insert("loops".into(), json!(loops));
        }
        return;
    }
    let mut omitted = json!({
        "count": e.points.len(),
        "limit": MAX_ROW_VERTICES,
        "reason": "vertex_limit",
        "fetch": FETCH_ALL_VERTICES,
    });
    if let Some(loops) = loops {
        omitted["loop_count"] = json!(loops.len());
    }
    map.insert("vertices_omitted".into(), omitted);
}

pub(super) fn entity_to_rich_json(
    e: &SceneEntity,
    doc: &CadDocument,
    scene: &NormalizedScene,
    include_points: bool,
) -> Value {
    let (layer_hidden, layer_frozen) = if scene.include_hidden_layers {
        (scene.is_layer_hidden(&e.layer), scene.is_layer_frozen(&e.layer))
    } else {
        (false, false)
    };
    let mut map = serde_json::Map::new();
    if let Some(origin) = &e.pdf_origin {
        map.insert("pdf_origin".into(), json!(origin));
    }
    map.insert("handle".into(), json!(e.handle_hex));
    map.insert("type".into(), json!(e.etype));
    map.insert("layer".into(), json!(e.layer));
    map.insert("layer_hidden".into(), json!(layer_hidden));
    map.insert("layer_frozen".into(), json!(layer_frozen));
    map.insert("color".into(), json!(e.aci));
    map.insert("bbox".into(), json!(e.bbox));
    map.insert("length".into(), json!(e.length));
    map.insert("area".into(), json!(e.area));
    if let Some(perimeter) = e.perimeter() {
        map.insert("perimeter".into(), json!(perimeter.ok()));
        if let Err(reason) = perimeter {
            map.insert("perimeter_unavailable_reason".into(), json!(reason));
        }
    }
    map.insert("closed".into(), json!(e.closed));
    if let Some(ref txt) = e.text {
        map.insert("text".into(), json!(txt));
    }
    if e.height > 0.0 {
        map.insert("height".into(), json!(e.height));
    }
    if e.rotation_deg != 0.0 {
        map.insert("rotation".into(), json!(e.rotation_deg));
    }
    insert_vertices(&mut map, e, include_points);
    if let Some(ref hg) = e.hatch {
        let total_pts: usize = hg.boundary_loops.iter().map(|l| l.points.len()).sum();
        if total_pts <= 16_384 {
            map.insert("hatch".into(), json!(&**hg));
        } else {
            map.insert(
                "hatch".into(),
                json!({
                    "pattern": &hg.pattern,
                    "boundary_loops_omitted": true,
                    "loop_count": hg.boundary_loops.len(),
                }),
            );
        }
    }
    let is_expanded_child = !e.block_path.is_empty() || e.source_document_id != 0;
    if is_expanded_child {
        // Expanded INSERT / XREF children reference block-local definition handles in
        // `doc.get_entity`, so reading raw coordinates leaks un-transformed (un-mirrored /
        // un-scaled / un-translated) geometry. Derive world coordinates from `SceneEntity`
        // (`points` / `bbox`), which already carry the full INSERT transform.
        match e.etype.as_str() {
            "LINE" if e.points.len() >= 2 => {
                map.insert("start".into(), json!(e.points[0]));
                map.insert("end".into(), json!(e.points[e.points.len() - 1]));
            }
            "CIRCLE" => {
                let cx = (e.bbox[0] + e.bbox[2]) * 0.5;
                let cy = (e.bbox[1] + e.bbox[3]) * 0.5;
                let r = ((e.bbox[2] - e.bbox[0]).max(e.bbox[3] - e.bbox[1])) * 0.5;
                map.insert("center".into(), json!([cx, cy]));
                map.insert("radius".into(), json!(r));
            }
            _ => {}
        }
    } else if let Some(raw) = doc.get_entity(acadrust::Handle::new(e.handle)) {
        match raw {
            EntityType::Line(l) => {
                map.insert("start".into(), json!([l.start.x, l.start.y]));
                map.insert("end".into(), json!([l.end.x, l.end.y]));
            }
            EntityType::Circle(c) => {
                map.insert("center".into(), json!([c.center.x, c.center.y]));
                map.insert("radius".into(), json!(c.radius));
            }
            EntityType::Arc(a) => {
                map.insert("center".into(), json!([a.center.x, a.center.y]));
                map.insert("radius".into(), json!(a.radius));
                map.insert("start_angle".into(), json!(a.start_angle.to_degrees()));
                map.insert("end_angle".into(), json!(a.end_angle.to_degrees()));
            }
            EntityType::Dimension(d) => {
                let m = d.measurement();
                if m.is_finite() {
                    map.insert("measurement".into(), json!(m));
                }
            }
            other => {
                if let Some(ins) = cad_kernel::as_insert(other) {
                    map.insert("block_name".into(), json!(ins.block_name));
                    map.insert("center".into(), json!([ins.insert_point.x, ins.insert_point.y]));
                    map.insert("scale".into(), json!([ins.x_scale(), ins.y_scale()]));
                    map.insert("rotation".into(), json!(ins.rotation.to_degrees()));
                }
            }
        }
    }
    Value::Object(map)
}

#[derive(Debug, Clone)]
struct ProtectedSig {
    handle: String,
    etype: String,
    layer: String,
    bbox: [f64; 4],
    length: f64,
    area: f64,
    text: Option<String>,
}

fn collect_protected_sigs(
    scene: &NormalizedScene,
    layers: &HashSet<String>,
    handles: &HashSet<String>,
) -> BTreeMap<String, ProtectedSig> {
    let mut out = BTreeMap::new();
    for e in &scene.entities {
        let h_up = e.handle_hex.to_ascii_uppercase();
        let layer_hit = !layers.is_empty() && layers.contains(&e.layer.to_ascii_lowercase());
        let handle_hit = !handles.is_empty() && handles.contains(&h_up);
        if !layer_hit && !handle_hit {
            continue;
        }
        let key = match &e.sub_id {
            Some(sub) => format!("{h_up}#{sub}"),
            None => h_up.clone(),
        };
        out.insert(
            key,
            ProtectedSig {
                handle: h_up,
                etype: e.etype.clone(),
                layer: e.layer.clone(),
                bbox: e.bbox,
                length: e.length,
                area: e.area,
                text: e.text.clone(),
            },
        );
    }
    out
}

pub(super) fn verify_protected_geometry(
    before_path: &str,
    after_path: &str,
    layers: &[String],
    handles: &[String],
    tol: f64,
) -> Result<Value, String> {
    if layers.is_empty() && handles.is_empty() {
        return Ok(json!({ "ok": true, "checked": 0 }));
    }
    let layer_set: HashSet<String> = layers.iter().map(|s| s.to_ascii_lowercase()).collect();
    let handle_set: HashSet<String> = handles.iter().map(|s| s.to_ascii_uppercase()).collect();
    let before_scene =
        crate::scene_ir::load_scene_with_hidden_layers(before_path, "auto", false, true)?;
    let after_scene =
        crate::scene_ir::load_scene_with_hidden_layers(after_path, "auto", false, true)?;

    let before = collect_protected_sigs(&before_scene, &layer_set, &handle_set);
    let after = collect_protected_sigs(&after_scene, &layer_set, &handle_set);

    let mut violations: Vec<Value> = Vec::new();
    for (k, b) in &before {
        match after.get(k) {
            None => {
                violations.push(json!({
                    "kind": "removed",
                    "handle": b.handle,
                    "layer": b.layer,
                    "type": b.etype,
                }));
            }
            Some(a) => {
                let bbox_drift = b
                    .bbox
                    .iter()
                    .zip(a.bbox.iter())
                    .map(|(x, y)| (x - y).abs())
                    .fold(0.0_f64, f64::max);
                let len_drift = (b.length - a.length).abs();
                let area_drift = (b.area - a.area).abs();
                if a.etype != b.etype
                    || !a.layer.eq_ignore_ascii_case(&b.layer)
                    || a.text != b.text
                    || bbox_drift > tol
                    || len_drift > tol
                    || area_drift > tol.max(1e-3)
                {
                    violations.push(json!({
                        "kind": "modified",
                        "handle": b.handle,
                        "layer": b.layer,
                        "type": b.etype,
                        "bbox_drift": bbox_drift,
                        "length_drift": len_drift,
                        "area_drift": area_drift,
                    }));
                }
            }
        }
    }
    for (k, a) in &after {
        if !before.contains_key(k) {
            violations.push(json!({
                "kind": "unexpected_addition",
                "handle": a.handle,
                "layer": a.layer,
                "type": a.etype,
            }));
        }
    }

    if !violations.is_empty() {
        return Err(
            json!({
                "code": "COACH_PROTECTED_GEOMETRY_MODIFIED",
                "name": "CoachError",
                "message": format!(
                    "Protected geometry violated ({} change(s) across layers={:?}, handles={:?})",
                    violations.len(),
                    layers,
                    handles
                ),
                "detail": {
                    "violations": violations,
                    "tol": tol,
                }
            })
            .to_string(),
        );
    }

    Ok(json!({
        "ok": true,
        "checked": before.len(),
        "layers": layers,
        "handles": handles,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brute_force_duplicate_segments(segs: &[FlatSegment], tol: f64) -> Vec<Value> {
        let mut clusters: Vec<(String, String, [f64; 2], [f64; 2], f64, Vec<String>)> = Vec::new();
        for s in segs {
            let (p1, p2) = canonical_pair(s);
            let layer_low = s.layer.to_ascii_lowercase();
            let mut matched = false;
            for c in &mut clusters {
                if c.1 != layer_low {
                    continue;
                }
                let d1 = (c.2[0] - p1[0]).hypot(c.2[1] - p1[1]);
                let d2 = (c.3[0] - p2[0]).hypot(c.3[1] - p2[1]);
                if d1 <= tol && d2 <= tol {
                    c.5.push(s.handle.clone());
                    matched = true;
                    break;
                }
            }
            if !matched {
                clusters.push((s.layer.clone(), layer_low, p1, p2, s.length, vec![s.handle.clone()]));
            }
        }
        clusters
            .into_iter()
            .filter(|c| c.5.len() >= 2)
            .map(|c| {
                json!({
                    "layer": c.0,
                    "p1": c.2,
                    "p2": c.3,
                    "length": c.4,
                    "count": c.5.len(),
                    "handles": c.5,
                })
            })
            .collect()
    }

    #[test]
    fn duplicate_segments_rtree_matches_reference_order_and_handles_adversarial_cases() {
        let mut segs = Vec::new();
        let make = |id: usize, layer: &str, x1: f64, y1: f64, x2: f64, y2: f64| FlatSegment {
            handle: format!("{id:X}"),
            layer: layer.to_owned(),
            x1,
            y1,
            x2,
            y2,
            length: (x2 - x1).hypot(y2 - y1),
        };
        // Case-insensitive layers, reversed endpoints, jitter inside/outside tol=0.5,
        // and greedy seed tiebreak where seg 2 matches seed 0 before seed 1.
        segs.push(make(1, "Wall", 0.0, 0.0, 100.0, 0.0));
        segs.push(make(2, "WALL", 0.4, 0.0, 100.4, 0.0)); // within 0.5 of seed 1
        segs.push(make(3, "wall", 100.6, 0.0, 0.6, 0.0)); // reversed, outside seed 1, inside seed 2? No, matches new seed!
        segs.push(make(4, "Wall", 0.0, 0.0, 100.0, 0.0));
        segs.push(make(5, "Other", 0.0, 0.0, 100.0, 0.0));
        segs.push(make(6, "Other", 100.0, 0.0, 0.0, 0.0));
        // Add radial fan sharing origin (0, 0) + slight jitter within tol.
        for k in 0..120 {
            let ang = (k as f64) * 0.05;
            segs.push(make(100 + k, "Fan", 0.0, 0.0, ang.cos() * 50.0, ang.sin() * 50.0));
        }
        // Corner of L-inf box (dx=0.45, dy=0.45 => hypot=0.636 > tol=0.5) must NOT match.
        segs.push(make(300, "Wall", 0.45, 0.45, 100.0, 0.0));

        assert_eq!(
            find_duplicate_segments(&segs, Some(0.5), None),
            brute_force_duplicate_segments(&segs, 0.5)
        );
        // Huge tolerance must not overflow AABB corners.
        let huge = find_duplicate_segments(&segs, Some(f64::MAX / 2.0), None);
        assert_eq!(huge, brute_force_duplicate_segments(&segs, f64::MAX / 2.0));
    }

    #[test]
    fn duplicate_segments_rtree_handles_10k_jittered_stack_and_distinct_grid() {
        let mut segs = Vec::with_capacity(12_000);
        for i in 0..5_000 {
            let eps = ((i % 7) as f64) * 0.01;
            segs.push(FlatSegment {
                handle: format!("S{i}"),
                layer: "DUP".to_owned(),
                x1: eps,
                y1: 0.0,
                x2: 100.0 + eps,
                y2: 0.0,
                length: 100.0,
            });
        }
        for i in 0..5_000 {
            let x = (i % 100) as f64 * 10.0;
            let y = (i / 100) as f64 * 10.0;
            segs.push(FlatSegment {
                handle: format!("G{i}"),
                layer: "GRID".to_owned(),
                x1: x,
                y1: y,
                x2: x,
                y2: y + 8.0,
                length: 8.0,
            });
        }
        let out = find_duplicate_segments(&segs, Some(0.5), None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["count"], json!(5_000));
    }

    #[test]
    fn entity_to_rich_json_uses_world_coords_for_mirrored_insert_children() {
        let mut doc = acadrust::CadDocument::new();
        let mut ln = acadrust::entities::Line::new();
        ln.start = acadrust::Vector3::new(10.0, 20.0, 0.0);
        ln.end = acadrust::Vector3::new(30.0, 40.0, 0.0);
        let ln_handle = doc.add_entity(acadrust::entities::EntityType::Line(ln)).unwrap();

        let mut cir = acadrust::entities::Circle::new();
        cir.center = acadrust::Vector3::new(10.0, 0.0, 0.0);
        cir.radius = 5.0;
        let cir_handle = doc.add_entity(acadrust::entities::EntityType::Circle(cir)).unwrap();

        let mut arc = acadrust::entities::Arc::new();
        arc.center = acadrust::Vector3::new(10.0, 0.0, 0.0);
        arc.radius = 5.0;
        let arc_handle = doc.add_entity(acadrust::entities::EntityType::Arc(arc)).unwrap();

        let sc = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .unwrap();
        // Simulated negative-scale mirrored + translated INSERT children.
        let line_ent = SceneEntity {
            handle: ln_handle.value(),
            handle_hex: format!("{:X}", ln_handle.value()),
            etype: "LINE".into(),
            block_path: std::sync::Arc::from(vec!["MIRROR_BLK".to_owned()]),
            points: vec![[990.0, 20.0], [970.0, 40.0]],
            bbox: [970.0, 20.0, 990.0, 40.0],
            ..Default::default()
        };
        let line_json = entity_to_rich_json(&line_ent, &doc, &sc, false);
        assert_eq!(line_json["start"], json!([990.0, 20.0]));
        assert_eq!(line_json["end"], json!([970.0, 40.0]));

        let cir_ent = SceneEntity {
            handle: cir_handle.value(),
            handle_hex: format!("{:X}", cir_handle.value()),
            etype: "CIRCLE".into(),
            block_path: std::sync::Arc::from(vec!["MIRROR_BLK".to_owned()]),
            bbox: [970.0, -10.0, 990.0, 10.0],
            ..Default::default()
        };
        let cir_json = entity_to_rich_json(&cir_ent, &doc, &sc, false);
        assert_eq!(cir_json["center"], json!([980.0, 0.0]));
        assert_eq!(cir_json["radius"], json!(10.0));
        assert!(cir_json.get("vertices").is_none() && cir_json.get("vertices_omitted").is_none());

        // Un-transformed local ARC center/radius/angles must NOT leak onto expanded children.
        let arc_ent = SceneEntity {
            handle: arc_handle.value(),
            handle_hex: format!("{:X}", arc_handle.value()),
            etype: "ARC".into(),
            block_path: std::sync::Arc::from(vec!["MIRROR_BLK".to_owned()]),
            points: vec![[980.0, 10.0], [970.0, 0.0]],
            bbox: [970.0, 0.0, 980.0, 10.0],
            ..Default::default()
        };
        let arc_json = entity_to_rich_json(&arc_ent, &doc, &sc, false);
        assert!(arc_json.get("center").is_none());
        assert!(arc_json.get("start_angle").is_none());

        // Top-level (non-expanded) LINE still reads exact raw coordinates.
        let top_line = SceneEntity {
            handle: ln_handle.value(),
            handle_hex: format!("{:X}", ln_handle.value()),
            etype: "LINE".into(),
            points: vec![[10.0, 20.0], [30.0, 40.0]],
            bbox: [10.0, 20.0, 30.0, 40.0],
            ..Default::default()
        };
        let top_json = entity_to_rich_json(&top_line, &doc, &sc, false);
        assert_eq!(top_json["start"], json!([10.0, 20.0]));
        assert_eq!(top_json["end"], json!([30.0, 40.0]));
    }

    /// A DWG drawing with `Parent` (a dynamic definition whose graph is found only by
    /// its owner), its evaluated copy `*U1` (linked by the record's own
    /// `AcDbBlockRepBTag`) and the static `Bench`, one model-space INSERT of `*U1`
    /// and one of `Bench`.
    fn owner_only_dynamic_copy() -> acadrust::CadDocument {
        use acadrust::objects::{
            BlockEvaluationGraph, Dictionary, DynamicBlockData, DynamicBlockObject, ObjectType,
        };
        use acadrust::xdata::{ExtendedDataRecord, XDataValue};
        let mut doc = acadrust::CadDocument::new();
        doc.dwg_source_version = Some(acadrust::types::DxfVersion::AC1032);
        let mut handles = Vec::new();
        for (name, anonymous) in [("Parent", false), ("*U1", true), ("Bench", false)] {
            let mut record = acadrust::tables::BlockRecord::new(name);
            record.handle = doc.allocate_handle();
            record.flags.anonymous = anonymous;
            handles.push(record.handle);
            doc.block_records.add(record).expect("add block");
        }
        let (root, node) = (doc.allocate_handle(), doc.allocate_handle());
        let mut dict = Dictionary::new();
        dict.handle = root;
        dict.owner = handles[0];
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
        tag.add_value(XDataValue::Handle(handles[0]));
        doc.set_object_xdata_record(handles[1], tag);
        for (name, x) in [("*U1", 0.0), ("Bench", 10.0)] {
            let insert = acadrust::entities::Insert::new(name, acadrust::Vector3::new(x, 0.0, 0.0));
            doc.add_entity(EntityType::Insert(Box::new(insert))).expect("insert");
        }
        doc
    }

    #[test]
    fn insert_block_filter_decides_every_placement_by_one_index() {
        let doc = owner_only_dynamic_copy();
        let scene =
            crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
                .unwrap();
        let placements: Vec<LayoutPlacement<'_>> = doc
            .entities()
            .filter(|e| cad_kernel::as_insert(e).is_some())
            .map(|entity| LayoutPlacement { entity, viewport_space: None, bbox: None })
            .collect();
        assert_eq!(placements.len(), 2);
        let layers = HashSet::new();
        let filter = |block| InsertFilter { block, layers: &layers, include_hidden: true };
        let path = Path::new("fixture.dwg");
        let blocks = |rows: Vec<Value>| -> Vec<String> {
            let mut names: Vec<String> =
                rows.iter().map(|r| r["block"].as_str().unwrap().to_owned()).collect();
            names.sort();
            names
        };

        // Positive: the copy is listed by its parent's name, through the public entry
        // (one fresh index) and through an index built from this drawing.
        assert_eq!(
            blocks(extract_inserts(&doc, path, &placements, &scene, &filter(Some("PARENT")))),
            ["*U1"]
        );
        let full = crate::BlockNameFilter::with_index(
            "parent",
            cad_kernel::DynamicBlockIndex::with_owned_dictionaries(doc.owned_dictionaries()),
        );
        let rows = collect_inserts(&doc, path, &placements, &scene, &filter(Some("parent")), Some(&full));
        assert_eq!(blocks(rows), ["*U1"]);
        // No block filter lists every placement; the static block by its own name.
        assert_eq!(
            blocks(extract_inserts(&doc, path, &placements, &scene, &filter(None))),
            ["*U1", "Bench"]
        );
        assert_eq!(
            blocks(extract_inserts(&doc, path, &placements, &scene, &filter(Some("bench")))),
            ["Bench"]
        );

        // Negative: an index whose owner table lacks Parent proves every placement is
        // decided by the filter's one index; a per-INSERT walk over every object would
        // still find the graph and list the copy.
        let blind = crate::BlockNameFilter::with_index(
            "parent",
            cad_kernel::DynamicBlockIndex::with_owned_dictionaries(Default::default()),
        );
        let rows = collect_inserts(&doc, path, &placements, &scene, &filter(Some("parent")), Some(&blind));
        assert!(rows.is_empty(), "{rows:?}");
    }
}
