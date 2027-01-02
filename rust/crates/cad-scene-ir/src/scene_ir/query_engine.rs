//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
use super::*;

pub use super::array_page::{QueryCountBucket, QueryCountsOpts, QueryCountsOutput};

/// Compositional entity filter (`bbox ∧ layers ∧ etypes ∧ block_name ∧ text_filter ∧ include_occluded ∧ include_hidden_layers`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SceneQueryFilter<'a> {
    pub bbox: Option<[f64; 4]>,
    pub layers: &'a [String],
    pub etypes: &'a [String],
    pub block_name: Option<&'a str>,
    pub text_filter: Option<(&'a str, bool)>,
    pub include_occluded: bool,
    pub include_hidden_layers: bool,
}

/// Deterministic cursor window (`limit == 0` means unbounded).
#[derive(Debug, Clone, Copy, Default)]
pub struct PageCursor {
    pub offset: usize,
    pub limit: usize,
}

/// Lower-case entity type names a `--type` filter accepts even when the drawing has none of them:
/// DXF entity types (`cad_kernel::dxftype_name`), synthetic scene rows and filter aliases.
const KNOWN_ENTITY_TYPES: &[&str] = &[
    "point", "line", "circle", "arc", "ellipse", "polyline", "lwpolyline", "text", "mtext", "spline",
    "helix", "dimension", "hatch", "solid", "trace", "3dface", "insert", "minsert", "ray", "xline",
    "viewport", "attdef", "attrib", "leader", "multileader", "mline", "mesh", "image", "3dsolid",
    "region", "body", "surface", "acad_table", "tolerance", "polyface", "wipeout", "shape", "underlay",
    "ole2frame", "polygonmesh", "acad_proxy_entity", "unknown", "other",
    // synthetic scene rows
    "acad_table_cell", "acad_table_field", "acad_proxy_text", "vertical_label", "callout_cluster",
    "design_note", "stitched_token", "ole2meta", "ole2table", "placeholder", "proxy", "segments",
    "table", "linetype",
    // aliases understood by the type filter
    "any_text", "dim", "mleader", "native_table", "acad_table_cell_direct",
];

/// Requested `--type` values that are neither known entity types nor present in `observed`
/// (lower-case etypes of the loaded scene).
fn unknown_entity_types<'t>(etypes: &'t [String], observed: &HashSet<String>) -> Vec<&'t str> {
    etypes
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .filter(|t| {
            let low = t.to_ascii_lowercase();
            let canon = crate::canonical_entity_type(&low);
            !KNOWN_ENTITY_TYPES.contains(&low.as_str())
                && !KNOWN_ENTITY_TYPES.contains(&canon)
                && !observed.contains(&low)
                && !observed.contains(canon)
        })
        .collect()
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(ca != *cb)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Closest known entity type within a small edit distance (`TXT` -> `TEXT`, `LWPOLYLIN` -> `LWPOLYLINE`).
fn closest_entity_type(raw: &str) -> Option<&'static str> {
    let low = raw.to_ascii_lowercase();
    KNOWN_ENTITY_TYPES
        .iter()
        .map(|k| (edit_distance(&low, k), *k))
        .filter(|(d, k)| *d <= 2usize.max(k.len() / 4))
        .min_by_key(|(d, _)| *d)
        .map(|(_, k)| k)
}

/// Reject `--type` values that cannot match anything instead of silently returning zero rows (#258).
pub fn validate_entity_types(scene: &NormalizedScene, etypes: &[String]) -> Result<(), String> {
    if etypes.is_empty() {
        return Ok(());
    }
    let observed: HashSet<String> = scene.entities.iter().map(|e| e.etype.to_ascii_lowercase()).collect();
    let unknown = unknown_entity_types(etypes, &observed);
    if unknown.is_empty() {
        return Ok(());
    }
    let listed = unknown.iter().map(|u| format!("'{u}'")).collect::<Vec<_>>().join(", ");
    let guesses: Vec<String> = unknown
        .iter()
        .filter_map(|u| closest_entity_type(u).map(|k| format!("'{}'", k.to_ascii_uppercase())))
        .collect();
    let did_you_mean = if guesses.is_empty() {
        String::new()
    } else {
        format!(" (did you mean {}?)", guesses.join(", "))
    };
    Err(format!(
        "InvalidArgs: unknown entity type {listed}{did_you_mean}; valid --type values include LINE, \
         LWPOLYLINE, POLYLINE, CIRCLE, ARC, TEXT, MTEXT, INSERT, DIMENSION, HATCH, LEADER, MULTILEADER, \
         and ANY_TEXT for every text entity; run `maiyulao-cad query --help` for the full list"
    ))
}

impl PageCursor {
    pub const fn new(offset: usize, limit: usize) -> Self {
        Self { offset, limit }
    }
}

/// Full execution options for single-layout or multi-layout scene queries.
#[derive(Debug, Clone, Copy)]
pub struct QueryExecOpts<'a> {
    pub auto_rotate: bool,
    pub filter: SceneQueryFilter<'a>,
    pub cursor: PageCursor,
    pub include_points: bool,
    pub include_raw_text: bool,
    pub instances: bool,
}

impl Default for QueryExecOpts<'_> {
    fn default() -> Self {
        Self {
            auto_rotate: true,
            filter: SceneQueryFilter::default(),
            cursor: PageCursor::default(),
            include_points: false,
            include_raw_text: false,
            instances: false,
        }
    }
}

/// Filter + cursor options for block instance queries.
#[derive(Debug, Clone, Copy)]
pub struct BlockInstanceQueryOpts<'a> {
    pub auto_rotate: bool,
    pub block_filter: Option<&'a str>,
    pub bbox: Option<[f64; 4]>,
    pub layers: &'a [String],
    pub cursor: PageCursor,
}

impl Default for BlockInstanceQueryOpts<'_> {
    fn default() -> Self {
        Self {
            auto_rotate: true,
            block_filter: None,
            bbox: None,
            layers: &[],
            cursor: PageCursor::default(),
        }
    }
}

/// Owned entity row preserving `include_points` and viewport `source_ref` fidelity
/// without allocating an intermediate `serde_json::Value`.
#[derive(Debug, Clone)]
pub struct OwnedQueryEntity {
    pub entity: SceneEntity,
    pub include_points: bool,
    pub include_raw_text: bool,
    pub viewport_ref: Option<(usize, u128)>,
    pub layer_hidden: bool,
    pub layer_frozen: bool,
}

impl Serialize for OwnedQueryEntity {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        QueryEntity {
            entity: &self.entity,
            include_points: self.include_points,
            include_raw_text: self.include_raw_text,
            viewport_ref: self.viewport_ref,
            layer_hidden: self.layer_hidden,
            layer_frozen: self.layer_frozen,
            own: None,
        }
        .serialize(serializer)
    }
}

/// Layout-tagged row flattened directly during serialization (zero per-row `to_value` heap copy).
#[derive(Debug, Clone, Serialize)]
pub struct LayoutTaggedRow<T> {
    #[serde(flatten)]
    pub row: T,
    pub layout: String,
}

/// Per-layout completeness/degradation diagnostics for multi-layout queries.
#[derive(Debug, Clone, Serialize)]
pub struct LayoutQueryDiagnostic {
    pub layout: String,
    pub scene_truncated: bool,
    pub cycle_refs_count: usize,
    pub depth_truncated_count: usize,
    pub invalid_entities_skipped: usize,
    pub missing_shx_fonts: Vec<String>,
    pub missing_xrefs_count: usize,
    pub degraded_reasons: Vec<String>,
}

/// Payload section of [`MultiLayoutQueryPage`] matching exact CLI/MCP wire schema.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum MultiLayoutQueryPayload {
    Entities {
        entities: Vec<LayoutTaggedRow<OwnedQueryEntity>>,
    },
    TextEntities {
        hits: Vec<LayoutTaggedRow<OwnedQueryEntity>>,
        entities: Vec<LayoutTaggedRow<OwnedQueryEntity>>,
    },
    Instances {
        instances: Vec<LayoutTaggedRow<BlockInstanceRow>>,
    },
    TextInstances {
        hits: Vec<LayoutTaggedRow<BlockInstanceRow>>,
        instances: Vec<LayoutTaggedRow<BlockInstanceRow>>,
    },
}

/// Strongly-typed response for multi-layout (`--layout all`) paged queries.
#[derive(Debug, Clone, Serialize)]
pub struct MultiLayoutQueryPage {
    pub ok: bool,
    pub multi_layout: bool,
    pub active_layout: &'static str,
    pub layout_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returned_hits: Option<usize>,
    pub total: usize,
    pub offset: usize,
    pub returned: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub layout_diagnostics: Vec<LayoutQueryDiagnostic>,
    pub degraded: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
    #[serde(flatten)]
    pub payload: MultiLayoutQueryPayload,
}

/// Query entities inside an already-built `NormalizedScene` using the full compositional
/// predicate intersection: `bbox ∧ layer ∧ type ∧ block ∧ text`, with deterministic cursor
/// pagination and optional `WIPEOUT` occlusion inclusion (`filter.include_occluded`).
pub fn query_scene_entities_in_scene_with_opts(
    scene: &NormalizedScene,
    filter: &SceneQueryFilter<'_>,
    cursor: PageCursor,
    include_points: bool,
) -> Result<QueryResult, String> {
    entity_page(scene, filter, cursor, |_| {}, owned_query_row(include_points))
}

pub fn owned_query_row(include_points: bool) -> impl Fn(usize, &SceneEntity) -> SceneEntity {
    move |_, src| {
        if include_points {
            src.clone()
        } else {
            SceneEntity {
                representation: src.representation,
                source_document_id: src.source_document_id,
                pdf_origin: src.pdf_origin.clone(),
                handle: src.handle,
                handle_hex: src.handle_hex.clone(),
                etype: src.etype.clone(),
                layer: src.layer.clone(),
                aci: src.aci,
                rgb: src.rgb,
                lineweight_mm: src.lineweight_mm,
                linetype: src.linetype.clone(),
                inherited_parent_layer: src.inherited_parent_layer,
                space: src.space.clone(),
                block_path: src.block_path.clone(),
                insert_handle_path: src.insert_handle_path.clone(),
                sub_id: src.sub_id.clone(),
                contributors: src.contributors.clone(),
                bbox: src.bbox,
                text: src.text.clone(),
                raw_text: src.raw_text.clone(),
                points: Vec::new(),
                hatch_paths: src.hatch_paths.as_deref().and_then(HatchPaths::perimeter_only),
                hatch: None,
                multileader: None,
                dimension: None,
                length: src.length,
                area: src.area,
                closed: src.closed,
                height: src.height,
                rotation_deg: src.rotation_deg,
                text_frame_mirrored: src.text_frame_mirrored,
                custom_decoded_text: src.custom_decoded_text,
                occluded_by_wipeout: src.occluded_by_wipeout,
                nonplot_in_source: src.nonplot_in_source,
                area_omitted: src.area_omitted,
                seg_curvatures: Vec::new(),
                projected_arc: None,
                spline_map: None,
                curve_segments: None,
                // The shared planar definition carries width evidence even
                // when the owned compatibility path omits scene points.
                spatial: src
                    .spatial
                    .as_ref()
                    .filter(|s| matches!(s.geometry.as_ref(), spatial::Geometry::Planar { .. }))
                    .cloned(),
            }
        }
    }
}

/// Serialize a query without copying geometry or per-instance metadata.
pub fn query_entity_view<'a>(
    scene: &'a NormalizedScene,
    filter: &SceneQueryFilter<'_>,
    cursor: PageCursor,
    include_points: bool,
) -> Result<QueryResult<QueryEntity<'a>>, String> {
    entity_page(
        scene,
        filter,
        cursor,
        |_| {},
        |index, entity| {
            let (layer_hidden, layer_frozen) = scene.row_hidden_flags(&entity.layer);
            QueryEntity {
                entity,
                include_points,
                include_raw_text: false,
                viewport_ref: source::viewport_ref(scene, index),
                layer_hidden,
                layer_frozen,
                own: None,
            }
        },
    )
}

/// Whether a lower-cased `--block` pattern has the shape of an anonymous block reference
/// (`*U4`, `*D12`, `*X3`, `*T1`, `*E7`, `*A9`: `*`, one of `UDXTEA`, then only digits).
///
/// Such names are always matched literally in entity mode. They are drawing-local, so a name
/// copied from another layout or drawing that is absent here matches nothing rather than
/// globbing its leading `*` onto unrelated blocks such as `LU4`.
fn is_anonymous_block_ref(pat_lower: &str) -> bool {
    let b = pat_lower.as_bytes();
    b.len() >= 3
        && b[0] == b'*'
        && matches!(b[1], b'u' | b'd' | b'x' | b't' | b'e' | b'a')
        && b[2..].iter().all(u8::is_ascii_digit)
}

/// Match `text` against a glob `pattern` where `*` matches any sequence of characters and `?`
/// matches any single character (a whole Unicode scalar). `pattern` must already be
/// ASCII-lower-cased; `text` is compared ASCII case-insensitively without allocating, the same
/// folding as the raw INSERT listings ([`crate::text_decode::block_name_filter_matches`]).
fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    let next_char_len = |idx: usize| {
        text.get(idx..).and_then(|s| s.chars().next()).map_or(1, char::len_utf8)
    };
    while ti < t.len() {
        if pi < p.len() && p[pi] == b'?' {
            pi += 1;
            ti += next_char_len(ti);
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti].to_ascii_lowercase() {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            // `text` is valid UTF-8 and every advance steps a whole `char` from a char boundary
            // via `char::len_utf8()`, so `next` stays on a boundary and `next <= t.len()`.
            let next = st + next_char_len(st);
            pi = sp + 1;
            ti = next;
            star = Some((sp, next));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// Entity-mode `--block`, resolving dynamic block names via [`BlockInstanceRow`] placements
/// without silently widening entity mode to substring matching.
///
/// Names compare ASCII case-insensitively, like instance mode and the raw INSERT listings
/// ([`crate::text_decode::block_name_filter_matches`]). A pattern is an exact name unless it
/// contains `*`/`?`; it still matches literally when it equals a block name present in the scene
/// or has the shape of an anonymous reference ([`is_anonymous_block_ref`]); otherwise it is a
/// `*`/`?` glob. An empty pattern matches nothing.
///
/// `SceneEntity::block_path` carries only raw reference names, so a dynamic block's children
/// read `*U40` there and its resolved name lives on the instance row alone. An entity belongs to
/// every instance whose complete placement path prefixes its own `insert_handle_path`, which also
/// reaches entities nested any depth below a matching ancestor. Rows without an instance (no
/// placement row was produced for them) still match on their raw `block_path` names.
///
/// All per-name work happens once in [`BlockFilter::new`]: literal mode compares without
/// allocating, and glob mode evaluates each distinct `block_path` name once, so
/// [`BlockFilter::matches_entity`] on the hot path is only slice/set lookups or a byte compare.
///
/// Combined filtering notes:
/// - `placements` is collected from all `scene.block_instances` rows before `--layer` and `--bbox`
///   are applied to individual entities in [`entity_page`]. Thus `--block Window --layer A-TEXT`
///   matches a child entity on `A-TEXT` even when its enclosing `Window` INSERT resides on
///   `A-WALL`, and `--bbox` tests individual entity envelopes via `entity_rtree` rather than
///   instance envelopes via `block_rtree`.
/// - Under an enclosing XCLIP (`model_vp_cache.rs`), an empty/fully-clipped insert cell whose
///   origin falls outside the clip boundary is dropped from `scene.block_instances` (and emits no
///   entities); any entity still present without an instance row falls back to raw `block_path`,
///   so it matches its `*U` name but not its dynamic name (pinned by the scene test
///   `entity_block_filter_orphaned_by_xclip_falls_back_to_raw_block_path_only`).
struct BlockFilter<'a> {
    /// ASCII-lower-cased pattern.
    pat: String,
    /// `Some` in glob mode: the distinct raw `block_path` names the glob matches.
    glob_hits: Option<HashSet<&'a str>>,
    placements: HashSet<&'a [String]>,
}

impl<'a> BlockFilter<'a> {
    fn new(scene: &'a NormalizedScene, pattern: &str) -> Self {
        let pat = pattern.to_ascii_lowercase();
        let mut glob_hits = None;
        if !pat.is_empty() && pat.contains(['*', '?']) && !is_anonymous_block_ref(&pat) {
            let names: HashSet<&'a str> = scene
                .entities
                .iter()
                .flat_map(|ent| ent.block_path.iter().map(String::as_str))
                .collect();
            let literal_present = names.iter().any(|n| n.eq_ignore_ascii_case(&pat))
                || scene.block_instances.iter().any(|inst| {
                    inst.block_name.eq_ignore_ascii_case(&pat)
                        || inst.raw_block_name.eq_ignore_ascii_case(&pat)
                });
            if !literal_present {
                glob_hits = Some(
                    names
                        .into_iter()
                        .filter(|n| wildcard_matches(&pat, n))
                        .collect::<HashSet<_>>(),
                );
            }
        }
        let placements = if pat.is_empty() {
            HashSet::new()
        } else {
            let glob = glob_hits.is_some();
            let hit = |name: &str| {
                if glob {
                    wildcard_matches(&pat, name)
                } else {
                    name.eq_ignore_ascii_case(&pat)
                }
            };
            scene
                .block_instances
                .iter()
                .filter(|inst| hit(&inst.block_name) || hit(&inst.raw_block_name))
                .map(|inst| &*inst.insert_handle_path)
                .collect()
        };
        Self {
            pat,
            glob_hits,
            placements,
        }
    }

    fn matches_entity(&self, ent: &SceneEntity) -> bool {
        if self.pat.is_empty() {
            return false;
        }
        let path = &*ent.insert_handle_path;
        if !self.placements.is_empty()
            && (1..=path.len()).any(|depth| self.placements.contains(&path[..depth]))
        {
            return true;
        }
        match &self.glob_hits {
            Some(hits) => {
                !hits.is_empty() && ent.block_path.iter().any(|n| hits.contains(n.as_str()))
            }
            None => ent.block_path.iter().any(|n| n.eq_ignore_ascii_case(&self.pat)),
        }
    }
}

/// Whether a row's etype is an `ACAD_TABLE_CELL`, normalized the same way the
/// `--type` filter normalizes etypes (trimmed, ASCII case-insensitive).
fn is_table_cell_etype(etype: &str) -> bool {
    etype.trim().eq_ignore_ascii_case("ACAD_TABLE_CELL")
}

pub fn entity_page<'a, Row>(
    scene: &'a NormalizedScene,
    filter: &SceneQueryFilter<'_>,
    cursor: PageCursor,
    mut observe: impl FnMut(&'a SceneEntity),
    project: impl Fn(usize, &'a SceneEntity) -> Row,
) -> Result<QueryResult<Row>, String> {
    let SceneQueryFilter {
        bbox,
        layers,
        etypes,
        block_name,
        text_filter,
        include_occluded,
        include_hidden_layers: _,
    } = *filter;
    let PageCursor { offset, limit } = cursor;
    let layer_set: HashSet<String> = layers.iter().map(|s| s.to_ascii_lowercase()).collect();
    let etype_set: HashSet<String> = etypes.iter().map(|s| s.trim().to_ascii_lowercase()).collect();
    let direct_cells = etype_set.contains("acad_table_cell_direct");
    let blk_filter = block_name.map(|s| BlockFilter::new(scene, s));
    let compiled_re = match text_filter {
        Some((pat, true)) => {
            if pat.len() > 2048 {
                return Err("Regex pattern exceeds maximum length of 2048 bytes".to_string());
            }
            Some(
                regex::RegexBuilder::new(pat)
                    .case_insensitive(true)
                    .size_limit(2 * 1024 * 1024)
                    .dfa_size_limit(2 * 1024 * 1024)
                    .build()
                    .map_err(|e| format!("Invalid regex '{pat}': {e}"))?,
            )
        }
        _ => None,
    };
    let needle_lower = match text_filter {
        Some((pat, false)) => Some(pat.to_lowercase()),
        _ => None,
    };

    let mut total = 0;
    let mut matched_indices = Vec::new();
    let mut visit = |idx: usize| {
        let ent = &scene.entities[idx];
        if !include_occluded && ent.occluded_by_wipeout {
            return;
        }
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            return;
        }
        let type_filter_name = if ent.custom_decoded_text
            && etype_set.contains("any_text")
            && ent.text.as_ref().is_some_and(|t| !t.trim().is_empty())
        {
            "TEXT"
        } else {
            ent.etype.as_str()
        };
        // For mixed type lists a direct cell matches in addition to the
        // ordinary filters. Exclude projections before counting and paging.
        let direct_cell = direct_cells
            && is_table_cell_etype(&ent.etype)
            && source::viewport(scene, idx).is_none();
        if !direct_cell
            && !crate::entity_matches_type_filter_with_text(
                type_filter_name,
                ent.text.as_deref(),
                &etype_set,
            )
        {
            return;
        }
        if let Some(ref blk) = blk_filter {
            if !blk.matches_entity(ent) {
                return;
            }
        }
        if text_filter.is_some() {
            let Some(txt) = ent.text.as_deref() else {
                return;
            };
            if txt.trim().is_empty() {
                return;
            }
            let matched = if let Some(ref re) = compiled_re {
                re.is_match(txt)
            } else if let Some(ref needle) = needle_lower {
                txt.to_lowercase().contains(needle)
            } else {
                false
            };
            if !matched {
                return;
            }
        }
        observe(ent);
        total += 1;
        if offset < scene.entities.len() {
            matched_indices.push(idx);
        }
    };
    if let Some(b) = bbox {
        let nb = normalize_bbox(b);
        let env = AABB::from_corners([nb[0], nb[1]], [nb[2], nb[3]]);
        for hit in scene.entity_rtree.locate_in_envelope_intersecting(env) {
            visit(hit.data);
        }
    } else {
        (0..scene.entities.len()).for_each(visit);
    }

    let anchor_xy = |e: &SceneEntity| -> (f64, f64) {
        e.text_anchor().map_or((e.bbox[0], e.bbox[1]), |p| (p[0], p[1]))
    };
    let cmp_indices = |&ia: &usize, &ib: &usize| {
        let ea = &scene.entities[ia];
        let eb = &scene.entities[ib];
        let (ax, ay) = anchor_xy(ea);
        let (bx, by) = anchor_xy(eb);
        // Preserve the historical anchor tie-breaker without claiming a physical handle.
        fn sort_handle(e: &SceneEntity) -> &str {
            e.contributors
                .as_ref()
                .and_then(|v| v.first())
                .map_or(&e.handle_hex, |p| &p.handle_hex)
        }
        // Full ties (e.g. one block inserted twice at one point) keep scene order, i.e. the draw-order
        // traversal that inspect.texts keeps with its stable sort, so `--offset` pages match inspect.
        crate::protocol::anchor_order((ax, ay, sort_handle(ea)), (bx, by, sort_handle(eb)))
            .then_with(|| ia.cmp(&ib))
    };

    let slice_start = offset.min(total);
    let remain = total - slice_start;
    let cap = if limit == 0 {
        remain
    } else {
        limit.min(remain)
    };
    let need_prefix = slice_start + cap;
    if cap > 0 && need_prefix < total / 4 {
        matched_indices.select_nth_unstable_by(need_prefix - 1, cmp_indices);
        matched_indices[..need_prefix].sort_by(cmp_indices);
    } else if cap > 0 {
        matched_indices.sort_by(cmp_indices);
    }

    let entities: Vec<_> = matched_indices
        .iter()
        .skip(slice_start)
        .take(cap)
        .map(|&idx| project(idx, &scene.entities[idx]))
        .collect();
    let returned = entities.len();
    let has_more = slice_start + returned < total;
    let degraded_reasons = query_input_reasons(scene);
    crate::cad_flow_step!(
        "query.filter",
        format!("layout={},l={},t={},bb={}", scene.active_layout, layers.len(), etypes.len(), usize::from(bbox.is_some())),
        format!("scanned={}->matched={},page={}", scene.entities.len(), total, returned)
    );
    Ok(QueryResult {
        snapshot_version: scene.doc_id().map(str::to_owned),
        ok: true,
        active_layout: scene.active_layout.clone(),
        units: scene.units.clone(),
        missing_shx_fonts: scene.missing_shx_fonts.clone(),
        total,
        offset: slice_start,
        returned,
        truncated: has_more || scene.truncated,
        next_offset: if has_more {
            Some(slice_start + returned)
        } else {
            None
        },
        depth_truncated_count: scene.depth_truncated_count,
        cycle_refs_count: scene.cycle_refs_count,
        invalid_entities_skipped: scene.invalid_entities_skipped,
        occluded_entities_count: scene.occluded_entities_count,
        degraded: !degraded_reasons.is_empty(),
        degraded_reasons,
        drawing_properties: None,
        entities,
    })
}

/// Query entities from disk with full structured options (`SceneQueryFilter` + `PageCursor`).
pub fn query_scene_entities_with_opts(
    path: &str,
    layout: &str,
    opts: &QueryExecOpts<'_>,
) -> Result<QueryResult, String> {
    QueryPage::load_with_opts(path, layout, opts.auto_rotate, &opts.filter, opts.cursor, false)?
        .entity_rows(
            opts.filter.include_occluded,
            owned_query_row(opts.include_points),
        )
        .map_err(String::from)
}

/// Public API 1: Query normalized entities with RTree spatial filter (`auto_rotate = true`).
pub fn query_scene_entities_rs(
    path: &str,
    layout: &str,
    filter: &SceneQueryFilter<'_>,
    include_points: bool,
    limit: usize,
) -> Result<QueryResult, String> {
    query_scene_entities_with_opts(
        path,
        layout,
        &QueryExecOpts {
            auto_rotate: true,
            filter: *filter,
            cursor: PageCursor::new(0, limit),
            include_points,
            include_raw_text: false,
            instances: false,
        },
    )
}

/// Strongly-typed multi-layout (`--layout all`) paged query preserving per-layout ordering
/// and counting all matches even after a page fills, with zero per-row `to_value` allocation.
pub fn query_layouts_paged_typed(
    path: &str,
    layouts: &[String],
    opts: &QueryExecOpts<'_>,
    mut bounds: impl FnMut(&str) -> Result<Option<[f64; 4]>, crate::CadError>,
) -> Result<MultiLayoutQueryPage, crate::CadError> {
    let mut entity_items: Vec<LayoutTaggedRow<OwnedQueryEntity>> = Vec::new();
    let mut instance_items: Vec<LayoutTaggedRow<BlockInstanceRow>> = Vec::new();
    let mut total = 0usize;
    let mut diagnostics: Vec<LayoutQueryDiagnostic> = Vec::new();
    let mut reasons: Vec<String> = Vec::new();
    let mut scene_truncated = false;
    let offset = opts.cursor.offset;
    let limit = opts.cursor.limit;
    let project_entity = owned_query_row(opts.include_points);

    for layout in layouts {
        let bbox = bounds(layout)?;
        let collected_len = if opts.instances {
            instance_items.len()
        } else {
            entity_items.len()
        };
        let remaining = limit.saturating_sub(collected_len);
        // Zero means unbounded. For count-only layouts use the clamped end cursor.
        let start = if limit != 0 && remaining == 0 {
            usize::MAX
        } else {
            offset.saturating_sub(total)
        };
        let filter = SceneQueryFilter {
            bbox,
            ..opts.filter
        };
        let page = QueryPage::load_exact_with_opts(
            path,
            layout,
            opts.auto_rotate,
            &filter,
            PageCursor::new(start, remaining),
            opts.instances,
        )?;
        let scene = &page.scene;
        let issues = if opts.instances {
            let result = page.instance_rows(Clone::clone)?;
            total += result.total;
            let active = result.active_layout;
            for row in result.instances {
                instance_items.push(LayoutTaggedRow {
                    row,
                    layout: active.clone(),
                });
            }
            result.degraded_reasons
        } else {
            let result = page.entity_rows(opts.filter.include_occluded, |index, entity| {
                let (layer_hidden, layer_frozen) = scene.row_hidden_flags(&entity.layer);
                OwnedQueryEntity {
                    entity: project_entity(index, entity),
                    include_points: opts.include_points,
                    include_raw_text: opts.include_raw_text,
                    viewport_ref: source::viewport_ref(scene, index),
                    layer_hidden,
                    layer_frozen,
                }
            })?;
            total += result.total;
            let active = result.active_layout;
            for row in result.entities {
                entity_items.push(LayoutTaggedRow {
                    row,
                    layout: active.clone(),
                });
            }
            result.degraded_reasons
        };
        scene_truncated |= scene.truncated;
        if !issues.is_empty()
            || scene.invalid_entities_skipped > 0
            || !scene.missing_shx_fonts.is_empty()
        {
            diagnostics.push(LayoutQueryDiagnostic {
                layout: scene.active_layout.clone(),
                scene_truncated: scene.truncated,
                cycle_refs_count: scene.cycle_refs_count,
                depth_truncated_count: scene.depth_truncated_count,
                invalid_entities_skipped: scene.invalid_entities_skipped,
                missing_shx_fonts: scene.missing_shx_fonts.clone(),
                missing_xrefs_count: scene.missing_xrefs_count,
                degraded_reasons: issues.clone(),
            });
            for issue in issues {
                if !reasons.contains(&issue) {
                    reasons.push(issue);
                }
            }
        }
    }

    let returned = if opts.instances {
        instance_items.len()
    } else {
        entity_items.len()
    };
    let start = offset.min(total);
    let end = start + returned;
    let has_text = opts.filter.text_filter.is_some();
    let payload = match (opts.instances, has_text) {
        (true, true) => MultiLayoutQueryPayload::TextInstances {
            hits: instance_items.clone(),
            instances: instance_items,
        },
        (true, false) => MultiLayoutQueryPayload::Instances {
            instances: instance_items,
        },
        (false, true) => MultiLayoutQueryPayload::TextEntities {
            hits: entity_items.clone(),
            entities: entity_items,
        },
        (false, false) => MultiLayoutQueryPayload::Entities {
            entities: entity_items,
        },
    };
    let (query, hit_count, returned_hits) = match opts.filter.text_filter {
        Some((pattern, _)) => (Some(pattern.to_string()), Some(total), Some(returned)),
        None => (None, None, None),
    };
    Ok(MultiLayoutQueryPage {
        ok: true,
        multi_layout: true,
        active_layout: "all",
        layout_count: layouts.len(),
        query,
        hit_count,
        returned_hits,
        total,
        offset: start,
        returned,
        truncated: end < total || scene_truncated,
        next_offset: (end < total).then_some(end),
        layout_diagnostics: diagnostics,
        degraded: !reasons.is_empty(),
        degraded_reasons: reasons,
        payload,
    })
}

/// Compatibility JSON-Value wrapper for untouched CLI/MCP callers; delegates to
/// [`query_layouts_paged_typed`].
#[allow(clippy::too_many_arguments)]
pub fn query_layouts_paged(
    path: &str,
    layouts: &[String],
    auto_rotate: bool,
    layers: &[String],
    types: &[String],
    block: Option<&str>,
    text_filter: Option<(&str, bool)>,
    instances: bool,
    include_points: bool,
    include_occluded: bool,
    offset: usize,
    limit: usize,
    mut bounds: impl FnMut(&str) -> Result<Option<[f64; 4]>, String>,
) -> Result<serde_json::Value, String> {
    let typed = query_layouts_paged_typed(
        path,
        layouts,
        &QueryExecOpts {
            auto_rotate,
            filter: SceneQueryFilter {
                bbox: None,
                layers,
                etypes: types,
                block_name: block,
                text_filter,
                include_occluded,
                include_hidden_layers: false,
            },
            cursor: PageCursor::new(offset, limit),
            include_points,
            include_raw_text: false,
            instances,
        },
        |lay| bounds(lay).map_err(crate::CadError::from),
    )?;
    serde_json::to_value(typed).map_err(|e| e.to_string())
}

/// Split a comma-separated `layer_filter` into trimmed, non-empty layer names.
///
/// Single CSV contract for every `layer_filter: Option<&str>` block-instance entry, identical to
/// CLI `--layer` (`parse_csv_list`) and SDK `stats_drawing(layer_filter=...)`. Commas (and
/// leading/trailing spaces) can never appear in an AutoCAD layer name, so `"A,B"` always means
/// the two layers `A` and `B`; blank tokens are dropped, and an all-blank filter means no filter.
pub fn split_layer_filter_csv(layer_filter: Option<&str>) -> Vec<String> {
    layer_filter
        .into_iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// List expanded block instances (including MINSERT grid rows/cols & ATTRIBs) with cursor pagination.
///
/// `layer_filter` is comma-separated; see [`split_layer_filter_csv`].
pub fn list_block_instances_in_scene_paged(
    scene: &NormalizedScene,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layer_filter: Option<&str>,
    offset: usize,
    limit: usize,
) -> BlockInstancesResult {
    block_instance_page(
        scene,
        block_filter,
        bbox,
        split_layer_filter_csv(layer_filter).as_slice(),
        PageCursor::new(offset, limit),
        |_| {},
        Clone::clone,
    )
}

/// Borrow placement paths and attributes from the same snapshot used for filtering.
pub fn block_instance_view<'a>(
    scene: &'a NormalizedScene,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    offset: usize,
    limit: usize,
) -> BlockInstancesResult<&'a BlockInstanceRow> {
    block_instance_page(
        scene,
        block_filter,
        bbox,
        layers,
        PageCursor::new(offset, limit),
        |_| {},
        std::convert::identity,
    )
}

pub fn block_instance_page<'a, Row>(
    scene: &'a NormalizedScene,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layers: &[impl AsRef<str>],
    cursor: PageCursor,
    mut observe: impl FnMut(&'a BlockInstanceRow),
    project: impl Fn(&'a BlockInstanceRow) -> Row,
) -> BlockInstancesResult<Row> {
    let PageCursor { offset, limit } = cursor;
    let blk_pat = block_filter.map(str::to_ascii_lowercase);
    let wanted: HashSet<_> = layers
        .iter()
        .map(|s| s.as_ref().to_ascii_lowercase())
        .collect();
    let mut instances = Vec::new();
    let mut total = 0;
    let mut duplicate_attrib_inserts = 0usize;
    let mut visit = |inst: &'a BlockInstanceRow| {
        if let Some(pat) = &blk_pat {
            if !crate::text_decode::block_name_filter_matches(
                &inst.block_name,
                &inst.raw_block_name,
                pat,
            ) {
                return;
            }
        }
        if !wanted.is_empty() && !wanted.contains(&inst.layer.to_ascii_lowercase()) {
            return;
        }
        observe(inst);
        duplicate_attrib_inserts += usize::from(inst.has_duplicate_attrib_tags());
        if total >= offset && (limit == 0 || instances.len() < limit) {
            instances.push(project(inst));
        }
        total += 1;
    };
    if let Some(b) = bbox {
        let nb = normalize_bbox(b);
        let env = AABB::from_corners([nb[0], nb[1]], [nb[2], nb[3]]);
        let mut idxs: Vec<_> = scene
            .block_rtree
            .locate_in_envelope_intersecting(env)
            .map(|item| item.data)
            .collect();
        idxs.sort_unstable();
        for i in idxs {
            visit(&scene.block_instances[i]);
        }
    } else {
        scene.block_instances.iter().for_each(visit);
    }
    let slice_start = offset.min(total);
    let returned = instances.len();
    let has_more = slice_start + returned < total;
    let mut degraded_reasons = scene.placement_reasons();
    if duplicate_attrib_inserts > 0 {
        // `attribs` keeps one value per tag; the full list rides in each row's `attrib_entries`.
        degraded_reasons.push(format!(
            "{}({duplicate_attrib_inserts})",
            cad_kernel::DUPLICATE_ATTRIB_TAGS_REASON
        ));
    }
    BlockInstancesResult {
        snapshot_version: scene.doc_id().map(str::to_owned),
        ok: true,
        active_layout: scene.active_layout.clone(),
        units: scene.units.clone(),
        total,
        offset: slice_start,
        returned,
        truncated: has_more || scene.truncated,
        next_offset: if has_more {
            Some(slice_start + returned)
        } else {
            None
        },
        degraded: !degraded_reasons.is_empty(),
        degraded_reasons,
        drawing_properties: None,
        instances,
        blocks: None,
        dynamic_blocks: None,
    }
}

/// List expanded block instances (including MINSERT grid rows/cols & ATTRIBs) in an already-built scene.
pub fn list_block_instances_in_scene(
    scene: &NormalizedScene,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layer_filter: Option<&str>,
    limit: usize,
) -> BlockInstancesResult {
    list_block_instances_in_scene_paged(scene, block_filter, bbox, layer_filter, 0, limit)
}

/// List expanded block instances from disk using [`BlockInstanceQueryOpts`].
pub fn list_block_instances_with_opts(
    path: &str,
    layout: &str,
    opts: &BlockInstanceQueryOpts<'_>,
) -> Result<BlockInstancesResult, String> {
    let filter = SceneQueryFilter {
        bbox: opts.bbox,
        layers: opts.layers,
        etypes: &[],
        block_name: opts.block_filter,
        text_filter: None,
        include_occluded: false,
        include_hidden_layers: false,
    };
    QueryPage::load_with_opts(path, layout, opts.auto_rotate, &filter, opts.cursor, true)?
        .instance_rows(Clone::clone)
        .map_err(String::from)
}

/// Compatibility wrapper for untouched callers; delegates to [`list_block_instances_with_opts`].
#[allow(clippy::too_many_arguments)]
pub fn list_block_instances_rs_paged(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layer_filter: Option<&str>,
    offset: usize,
    limit: usize,
) -> Result<BlockInstancesResult, String> {
    let layers = split_layer_filter_csv(layer_filter);
    list_block_instances_with_opts(
        path,
        layout,
        &BlockInstanceQueryOpts {
            auto_rotate,
            block_filter,
            bbox,
            layers: layers.as_slice(),
            cursor: PageCursor::new(offset, limit),
        },
    )
}

pub fn query_input_reasons(scene: &NormalizedScene) -> Vec<String> {
    scene.degraded_reasons()
}

/// Public API 2: List expanded block instances (`auto_rotate = true`).
pub fn list_block_instances_rs(
    path: &str,
    layout: &str,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layer_filter: Option<&str>,
    limit: usize,
) -> Result<BlockInstancesResult, String> {
    let layers = split_layer_filter_csv(layer_filter);
    list_block_instances_with_opts(
        path,
        layout,
        &BlockInstanceQueryOpts {
            auto_rotate: true,
            block_filter,
            bbox,
            layers: layers.as_slice(),
            cursor: PageCursor::new(0, limit),
        },
    )
}

#[cfg(test)]
mod type_filter_tests {
    use super::{closest_entity_type, edit_distance, is_table_cell_etype, unknown_entity_types};
    use std::collections::HashSet;

    fn types(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn known_aliases_and_observed_types_pass() {
        let observed: HashSet<String> = ["custom_row".to_string()].into_iter().collect();
        let ok = types(&["LINE", "any_text", "DIM", "mleader", "STITCHED_TOKEN", "3DSOLID", "custom_row"]);
        assert!(unknown_entity_types(&ok, &observed).is_empty());
    }

    #[test]
    fn unknown_types_are_reported_with_suggestions() {
        let observed = HashSet::new();
        let req = types(&["TEXT", "TXT", "NOPE_TYPE", "LWPOLYLIN"]);
        assert_eq!(unknown_entity_types(&req, &observed), vec!["TXT", "NOPE_TYPE", "LWPOLYLIN"]);
        assert_eq!(closest_entity_type("TXT"), Some("text"));
        assert_eq!(closest_entity_type("LWPOLYLIN"), Some("lwpolyline"));
        assert_eq!(closest_entity_type("NOPE_TYPE"), None);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }

    #[test]
    fn direct_table_cell_etype_match_is_case_insensitive() {
        let hits = ["ACAD_TABLE_CELL", "acad_table_cell", "Acad_Table_Cell", " ACAD_TABLE_CELL "];
        for etype in hits {
            assert!(is_table_cell_etype(etype), "{etype:?}");
        }
        let other = [
            "",
            "ACAD_TABLE",
            "ACAD_TABLE_FIELD",
            "ACAD_TABLE_CELL_DIRECT",
            "ACAD_TABLE_CELLS",
            "TEXT",
        ];
        for etype in other {
            assert!(!is_table_cell_etype(etype), "{etype:?}");
        }
    }
}

#[cfg(test)]
mod block_match_tests {
    use super::{is_anonymous_block_ref, wildcard_matches};

    #[test]
    fn wildcard_matches_star_and_question_without_regex() {
        assert!(wildcard_matches("window*", "window"));
        assert!(wildcard_matches("window*", "window2"));
        assert!(wildcard_matches("window*", "window_frame"));
        assert!(!wildcard_matches("window", "window2"));
        assert!(wildcard_matches("win?ow", "window"));
        assert!(!wildcard_matches("win?ow", "win12ow"));
        assert!(!wildcard_matches("*u4", "*u40"));
        assert!(wildcard_matches("*u4*", "*u40"));
        assert!(wildcard_matches("a*b*c", "axbbybzbc"));
        // As a raw glob, `*u7` matches `my_u7`; BlockFilter keeps anonymous-shaped `*U7` literal.
        assert!(wildcard_matches("*u7", "my_u7"));
        assert!(wildcard_matches("t\u{fc}r*", "t\u{fc}r_900"));
        assert!(wildcard_matches("", ""));
        assert!(!wildcard_matches("", "a"));
        assert!(wildcard_matches("*", ""));
    }

    #[test]
    fn wildcard_matches_folds_ascii_text_case_and_steps_whole_utf8_chars() {
        assert!(wildcard_matches("win?ow*", "WINDOW_Frame"));
        assert!(wildcard_matches("*u7", "MY_U7"));
        // `?` consumes one whole character, never a lone UTF-8 byte.
        assert!(wildcard_matches("t?r", "t\u{fc}r"));
        assert!(!wildcard_matches("t??r", "t\u{fc}r"));
        assert!(wildcard_matches("*?", "\u{20ac}"));
        assert!(wildcard_matches("*r", "t\u{fc}r"));
        // ASCII folding only, matching `block_name_filter_matches`: `\u{dc}` is not folded.
        assert!(!wildcard_matches("t\u{fc}r*", "T\u{dc}R"));
        assert!(wildcard_matches("t\u{dc}r*", "T\u{dc}R"));
    }

    /// #1328 review: star backtracking re-reads `t[st]` and steps whole UTF-8 sequences, so a
    /// multibyte char under `*` is never split and the backtrack index never reaches `t.len()`.
    #[test]
    fn wildcard_matches_backtracks_over_multibyte_chars_in_bounds() {
        assert!(wildcard_matches("*\u{20ac}x", "a\u{20ac}\u{20ac}x"));
        assert!(wildcard_matches("*?x", "\u{20ac}\u{20ac}x"));
        assert!(!wildcard_matches("*\u{20ac}", "a\u{20ac}b"));
        assert!(!wildcard_matches("*a", "\u{20ac}"));
        assert!(!wildcard_matches("*a", "\u{1f6aa}\u{fc}"));
        assert!(wildcard_matches("*\u{1f6aa}?", "x\u{1f6aa}\u{1f6aa}\u{fc}"));
        // Anonymous-block globs from the review: `*7`, `*`, `*U?`, `*U7` vs `*U70`.
        assert!(wildcard_matches("*7", "*u7"));
        assert!(wildcard_matches("*", "*u70"));
        assert!(wildcard_matches("*u?", "*u7"));
        assert!(!wildcard_matches("*u?", "*u70"));
        assert!(!wildcard_matches("*u7", "*u70"));
    }

    #[test]
    fn anonymous_block_ref_shape() {
        for pat in ["*u4", "*u40", "*d12", "*x3", "*t1", "*e7", "*a9"] {
            assert!(is_anonymous_block_ref(pat), "{pat}");
        }
        for pat in ["*u", "*u4*", "*u?", "*lu4", "*b4", "u4", "*u4a", "", "*", "**4"] {
            assert!(!is_anonymous_block_ref(pat), "{pat}");
        }
    }
}
