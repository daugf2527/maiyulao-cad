//! In-process handle state and method dispatch for `cad.open(path, opts?)`.

use super::decompiler::{decompile_document, decompile_document_with_opts, DecompileOpts};
use super::geometry_audit::{
    entity_to_rich_json, extract_dimensions, extract_inserts, extract_segments,
    find_duplicate_segments, layout_placements, point_in_polygon, scene_bbox, InsertFilter,
};
use crate::doc_loader::CachedCadDoc;
use crate::drawing::lineage::Index;
use crate::scene_ir::{
    extract_closed_loops_in_scene_with_all_opts, load_scene_snapshot_with_hidden, NormalizedScene,
    PageCursor, SceneQueryFilter,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) struct OpenDocHandle {
    pub path: PathBuf,
    pub path_str: String,
    pub layout: String,
    pub auto_rotate: bool,
    pub default_include_hidden: bool,
    pub cached: Arc<CachedCadDoc>,
    pub snapshot: String,
    pub version: crate::cache_version::FileVersion,
    lineage: std::sync::OnceLock<Result<Index, crate::CadError>>,
    layout_block_handle: std::sync::OnceLock<acadrust::Handle>,
    /// Layout each policy picks for each `layout` argument, resolved once per handle.
    picked_layouts: std::sync::Mutex<HashMap<(LayoutPolicy, String), PickedLayout>>,
}

/// Raw layout name, `layout_selection_reason`, and the layout `$TILEMODE` would pick.
type PickedLayout = (String, String, Option<String>);

/// How a scene method picks its layout when the call gives none of its own.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum LayoutPolicy {
    /// The handle's own view, as `texts`, `entities`, `dimensions` and `summary` read it: methods
    /// whose coordinates go in or come out (`loops`, `pointInLoop`) must share that frame, or a
    /// point taken from `texts` is tested against another layout's geometry.
    View,
    /// The layout `measure` takes off (Scheme A): `auto` is Model unless Model is empty (#1333).
    Measure,
}

pub(super) fn parse_string_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => s
            .split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

pub(super) fn parse_bbox_opt(v: Option<&Value>) -> Result<Option<[f64; 4]>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => crate::command_dispatch::parse_bbox4_str(s)
            .map(|(a, b, c, d)| Some([a, b, c, d]))
            .map_err(|e| e.to_string()),
        Some(Value::Array(arr)) if arr.len() == 4 => {
            let mut out = [0.0_f64; 4];
            for (i, item) in arr.iter().enumerate() {
                let n = item
                    .as_f64()
                    .filter(|x| x.is_finite())
                    .ok_or_else(|| format!("InvalidArgs: bbox[{i}] must be a finite number"))?;
                out[i] = n;
            }
            Ok(Some(out))
        }
        _ => Err("InvalidArgs: bbox must be a 4-number array or 'xmin,ymin,xmax,ymax'".to_owned()),
    }
}

/// [`parse_bbox_opt`] for any 4-number region option (`bbox`, `norm`), its errors naming it.
pub(super) fn parse_region_opt(
    opts: Option<&serde_json::Map<String, Value>>,
    name: &str,
) -> Result<Option<[f64; 4]>, crate::CadError> {
    parse_named_region(opts.and_then(|o| o.get(name)), name)
}

fn parse_named_region(v: Option<&Value>, name: &str) -> Result<Option<[f64; 4]>, crate::CadError> {
    parse_bbox_opt(v).map_err(|e| crate::CadError::from(e.replace("bbox", name)))
}

/// The `bbox` / `norm` region of `cad.query`, `cad.measure` and `cad.audit`.
///
/// Resolved by the CLI's `command_dispatch::resolve_bbox_or_norm_coords`, so a script gets the
/// same `[u0,v0,u1,v1]` validation, whole-sheet handling and projection as `--norm`, and an
/// explicit `bbox` wins as it does there. A `norm` the script asked for is never dropped in
/// favour of the whole drawing (#1408).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct RegionOpts {
    bbox: Option<[f64; 4]>,
    norm: Option<[f64; 4]>,
}

impl RegionOpts {
    pub(super) fn parse(
        opts: Option<&serde_json::Map<String, Value>>,
    ) -> Result<Self, crate::CadError> {
        Self::from_values(
            opts.and_then(|o| o.get("bbox")),
            opts.and_then(|o| o.get("norm")),
        )
    }

    pub(super) fn from_values(
        bbox: Option<&Value>,
        norm: Option<&Value>,
    ) -> Result<Self, crate::CadError> {
        Ok(Self {
            bbox: parse_named_region(bbox, "bbox")?,
            norm: parse_named_region(norm, "norm")?,
        })
    }

    pub(super) fn is_some(&self) -> bool {
        self.bbox.is_some() || self.norm.is_some()
    }

    /// The world box on `layout`: `norm` is projected onto that layout's robust extent.
    pub(super) fn resolve(
        &self,
        path: &str,
        layout: &str,
        auto_rotate: bool,
    ) -> Result<Option<[f64; 4]>, crate::CadError> {
        let tuple = |[a, b, c, d]: [f64; 4]| (a, b, c, d);
        crate::command_dispatch::resolve_bbox_or_norm_coords(
            path,
            layout,
            auto_rotate,
            self.bbox.map(tuple),
            self.norm.map(tuple),
            true,
        )
        .map(|r| r.map(|(a, b, c, d)| [a, b, c, d]))
    }

    /// Measure and audit project `norm` onto the layout measure picks for `"auto"`, as the
    /// CLI does; a `bbox` or a named layout needs no extra lookup.
    ///
    /// One box can only be projected from one layout's extent. A partial `norm` with
    /// `layout: "all"` is refused here: the CLI projects it onto each layout separately
    /// (`audit_all_layouts`), and projecting it once onto the combined extent would silently
    /// filter another region than the one asked for (#1408). Callers that do go layout by
    /// layout (`query` / `measure` with `"all"`) call [`Self::resolve`] per layout instead.
    pub(super) fn resolve_for_measure(
        &self,
        path: &str,
        layout: &str,
        auto_rotate: bool,
    ) -> Result<Option<[f64; 4]>, crate::CadError> {
        let Some([u0, v0, u1, v1]) = self.norm.filter(|_| self.bbox.is_none()) else {
            return self.resolve(path, layout, auto_rotate);
        };
        if layout.eq_ignore_ascii_case("all") {
            crate::error_classify::validate_norm4_typed(u0, v0, u1, v1)?;
            if crate::command_dispatch::norm_covers_whole_sheet((u0, v0, u1, v1)) {
                return Ok(None);
            }
            return Err(crate::CadError::invalid_args(
                "norm with layout \"all\" requires a single layout in a script; \
                 name one layout or pass a world bbox",
            ));
        }
        let (active, _) = crate::command_dispatch::resolve_measure_norm_layout(path, layout)?;
        self.resolve(path, &active, auto_rotate)
    }
}

/// Page size of `doc.entities()`, `doc.rawEntities()` and `doc.texts()` when no limit is given.
pub(super) const DEFAULT_DOC_LIMIT: usize = 100_000;

fn include_occluded(opts: Option<&serde_json::Map<String, Value>>) -> bool {
    opts.and_then(|o| o.get("include_occluded"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn include_points(opts: Option<&serde_json::Map<String, Value>>) -> Result<bool, crate::CadError> {
    let raw_rows = opts.and_then(|o| o.get("expand_blocks")).and_then(Value::as_bool) == Some(false);
    match opts.and_then(|o| o.get("include_points")) {
        None | Some(Value::Bool(false)) => Ok(false),
        Some(Value::Bool(true)) if raw_rows => Err(crate::CadError::invalid_args(
            "include_points needs expanded rows; remove expand_blocks: false",
        )),
        Some(Value::Bool(true)) => Ok(true),
        Some(_) => Err(crate::CadError::invalid_args("include_points must be boolean")),
    }
}

const SUMMARY_MAX_DEPTH: usize = 64;
const SUMMARY_MAX_MEMO_ENTRIES: usize = 50_000;

#[derive(Default, Clone)]
struct BlockSummaryDelta {
    visible_count: usize,
    hidden_count: usize,
    visible_by_layer: BTreeMap<String, usize>,
    hidden_by_layer: BTreeMap<String, usize>,
    block_counts: BTreeMap<String, usize>,
}

impl BlockSummaryDelta {
    fn add_scaled(&mut self, other: &Self, mult: usize) {
        self.visible_count = self.visible_count.saturating_add(other.visible_count.saturating_mul(mult));
        self.hidden_count = self.hidden_count.saturating_add(other.hidden_count.saturating_mul(mult));
        for (k, &v) in &other.visible_by_layer {
            *self.visible_by_layer.entry(k.clone()).or_insert(0) += v.saturating_mul(mult);
        }
        for (k, &v) in &other.hidden_by_layer {
            *self.hidden_by_layer.entry(k.clone()).or_insert(0) += v.saturating_mul(mult);
        }
        for (k, &v) in &other.block_counts {
            *self.block_counts.entry(k.clone()).or_insert(0) += v.saturating_mul(mult);
        }
    }
}

struct FastSummaryWalk<'a> {
    doc: &'a acadrust::CadDocument,
    layer_states: &'a std::collections::HashMap<String, cad_kernel::expander::LayerState>,
    canon_layers: &'a std::collections::HashMap<String, String>,
    visible_entity_count: usize,
    hidden_layer_entity_count: usize,
    raw_top_level_entity_count: usize,
    raw_top_level_hidden_count: usize,
    visible_by_layer: BTreeMap<String, usize>,
    hidden_by_layer: BTreeMap<String, usize>,
    raw_by_layer: BTreeMap<String, usize>,
    block_counts: BTreeMap<String, usize>,
    memo: std::collections::HashMap<(String, String, bool), BlockSummaryDelta>,
}

fn canonical_layer_map(doc: &acadrust::CadDocument) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::with_capacity(doc.layers.len());
    for l in doc.layers.iter() {
        map.entry(l.name.to_ascii_lowercase())
            .or_insert_with(|| l.name.clone());
    }
    map
}

fn is_skip_raw(e: &acadrust::EntityType) -> bool {
    matches!(
        e,
        acadrust::EntityType::Block(_)
            | acadrust::EntityType::BlockEnd(_)
            | acadrust::EntityType::Seqend(_)
            | acadrust::EntityType::AttributeEntity(_)
    )
}

fn is_skip_child(e: &acadrust::EntityType) -> bool {
    matches!(
        e,
        acadrust::EntityType::Block(_)
            | acadrust::EntityType::BlockEnd(_)
            | acadrust::EntityType::Seqend(_)
            | acadrust::EntityType::AttributeDefinition(_)
    )
}

impl<'a> FastSummaryWalk<'a> {
    fn new(
        doc: &'a acadrust::CadDocument,
        layer_states: &'a std::collections::HashMap<String, cad_kernel::expander::LayerState>,
        canon_layers: &'a std::collections::HashMap<String, String>,
    ) -> Self {
        Self {
            doc,
            layer_states,
            canon_layers,
            visible_entity_count: 0,
            hidden_layer_entity_count: 0,
            raw_top_level_entity_count: 0,
            raw_top_level_hidden_count: 0,
            visible_by_layer: BTreeMap::new(),
            hidden_by_layer: BTreeMap::new(),
            raw_by_layer: BTreeMap::new(),
            block_counts: BTreeMap::new(),
            memo: std::collections::HashMap::new(),
        }
    }

    fn canon_name(&self, raw: &str) -> String {
        let eff = if raw.is_empty() { "0" } else { raw };
        let low = eff.to_ascii_lowercase();
        self.canon_layers
            .get(&low)
            .cloned()
            .unwrap_or_else(|| eff.to_owned())
    }

    fn layer_state(&self, raw: &str) -> Option<&cad_kernel::expander::LayerState> {
        let eff = if raw.is_empty() { "0" } else { raw };
        self.layer_states.get(&eff.to_ascii_lowercase())
    }

    fn layer_hidden(&self, raw: &str) -> bool {
        self.layer_state(raw)
            .is_some_and(cad_kernel::expander::layer_hides_leaf)
    }

    fn visit_top_level(&mut self, e: &acadrust::EntityType) {
        if is_skip_raw(e) {
            return;
        }
        let c = e.common();
        let raw_layer = if c.layer.is_empty() { "0" } else { c.layer.as_str() };
        let canon = self.canon_name(raw_layer);
        let l_hidden = self.layer_hidden(raw_layer);
        if c.invisible || l_hidden {
            self.raw_top_level_hidden_count += 1;
        } else {
            self.raw_top_level_entity_count += 1;
        }
        if !c.invisible {
            *self.raw_by_layer.entry(canon.clone()).or_insert(0) += 1;
        }
        let mut visiting = HashSet::new();
        let delta = self.eval_entity(e, raw_layer, false, &mut visiting, 0);
        self.visible_entity_count += delta.visible_count;
        self.hidden_layer_entity_count += delta.hidden_count;
        for (k, v) in delta.visible_by_layer {
            *self.visible_by_layer.entry(k).or_insert(0) += v;
        }
        for (k, v) in delta.hidden_by_layer {
            *self.hidden_by_layer.entry(k).or_insert(0) += v;
        }
        for (k, v) in delta.block_counts {
            *self.block_counts.entry(k).or_insert(0) += v;
        }
    }

    fn eval_entity(
        &mut self,
        e: &acadrust::EntityType,
        parent_layer: &str,
        in_frozen_insert: bool,
        visiting: &mut HashSet<String>,
        depth: usize,
    ) -> BlockSummaryDelta {
        let mut out = BlockSummaryDelta::default();
        if is_skip_child(e) {
            return out;
        }
        let c = e.common();
        if c.invisible {
            return out;
        }
        let eff_layer =
            cad_kernel::expander::effective_child_layer(&c.layer, parent_layer, depth);
        let eff_layer = if eff_layer.is_empty() { "0" } else { eff_layer };
        let hidden = in_frozen_insert || self.layer_hidden(eff_layer);
        if let Some(ins) = cad_kernel::as_insert(e) {
            if depth >= SUMMARY_MAX_DEPTH || ins.block_name.is_empty() {
                return out;
            }
            let b_low = ins.block_name.to_ascii_lowercase();
            if !visiting.insert(b_low.clone()) {
                return out;
            }
            // A layer that is off hides only what is drawn on it, layer "0" content included;
            // the rest of the block stays visible.
            let frozen = in_frozen_insert
                || self.layer_state(eff_layer).is_some_and(cad_kernel::expander::layer_blocks_container);
            let eff_low = eff_layer.to_ascii_lowercase();
            let cache_key = (b_low.clone(), eff_low, frozen);
            let child_delta = if let Some(cached) = self.memo.get(&cache_key) {
                cached.clone()
            } else {
                let mut acc = BlockSummaryDelta::default();
                if let Some(br) = cad_kernel::resolve_insert_block(self.doc, ins) {
                    if !hidden {
                        *acc.block_counts.entry(ins.block_name.clone()).or_insert(0) += 1;
                    }
                    for &h in &br.entity_handles {
                        if let Some(ch) = self.doc.get_entity(h) {
                            let d = self.eval_entity(ch, eff_layer, frozen, visiting, depth + 1);
                            acc.add_scaled(&d, 1);
                        }
                    }
                }
                if self.memo.len() < SUMMARY_MAX_MEMO_ENTRIES {
                    self.memo.insert(cache_key, acc.clone());
                }
                acc
            };
            visiting.remove(&b_low);
            let mult = cad_kernel::minsert_raw_cell_count(ins).min(usize::MAX as u64) as usize;
            out.add_scaled(&child_delta, mult);
            return out;
        }
        let canon = self.canon_name(eff_layer);
        if hidden {
            out.hidden_count = 1;
            out.hidden_by_layer.insert(canon, 1);
        } else {
            out.visible_count = 1;
            out.visible_by_layer.insert(canon, 1);
        }
        out
    }
}

fn build_summary_layers(
    doc: &acadrust::CadDocument,
    layer_states: &std::collections::HashMap<String, cad_kernel::expander::LayerState>,
    ctx: &FastSummaryWalk<'_>,
) -> Vec<Value> {
    let mut layers_out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for layer in doc.layers.iter() {
        let low = layer.name.to_ascii_lowercase();
        if !seen.insert(low.clone()) {
            continue;
        }
        let st = layer_states.get(&low);
        let frozen = st.is_some_and(|s| s.frozen);
        let off = st.is_some_and(|s| s.off);
        let hidden = st.is_some_and(|s| !s.visible);
        let rgb = st.and_then(|s| s.true_color).map(|(r, g, b)| [r, g, b]);
        let color = cad_kernel::reported_aci(st.map_or(7, |s| s.aci), rgb);
        let name = layer.name.clone();
        let mut entry = json!({
            "name": name,
            "frozen": frozen,
            "off": off,
            "hidden": hidden,
            "color": color,
            "visible_count": ctx.visible_by_layer.get(&name).copied().unwrap_or(0),
            "hidden_count": ctx.hidden_by_layer.get(&name).copied().unwrap_or(0),
            "raw_top_level_count": ctx.raw_by_layer.get(&name).copied().unwrap_or(0),
        });
        if let Some(rgb) = rgb {
            entry["rgb"] = json!(rgb);
        }
        layers_out.push(entry);
    }
    for (name, &raw_cnt) in &ctx.raw_by_layer {
        if seen.insert(name.to_ascii_lowercase()) {
            layers_out.push(json!({
                "name": name,
                "frozen": false,
                "off": false,
                "hidden": false,
                "color": 7,
                "visible_count": ctx.visible_by_layer.get(name).copied().unwrap_or(0),
                "hidden_count": ctx.hidden_by_layer.get(name).copied().unwrap_or(0),
                "raw_top_level_count": raw_cnt,
            }));
        }
    }
    layers_out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    layers_out
}

/// The scene a scene method read, with the layout choice `measure` also reports.
struct LayoutScene {
    scene: Arc<NormalizedScene>,
    reason: String,
    per_tilemode: Option<String>,
}

impl LayoutScene {
    fn space(&self) -> &'static str {
        if self.scene.is_model_space {
            "model"
        } else {
            "paper"
        }
    }

    /// Name the layout on an object result, as `measure` does, so a sheet's viewport-projected
    /// coordinates, lengths and areas are never mistaken for model ones.
    fn stamp(&self, out: &mut Value) {
        if let Some(obj) = out.as_object_mut() {
            obj.insert("active_layout".into(), json!(self.scene.active_layout));
            obj.insert("layout_selection_reason".into(), json!(self.reason));
            obj.insert("active_layout_per_tilemode".into(), json!(self.per_tilemode));
            obj.insert("space".into(), json!(self.space()));
        }
    }

    /// Name the layout on every row of an array result, whose array itself has no room for it.
    fn stamp_rows(&self, rows: Vec<Value>) -> Value {
        let space = self.space();
        Value::Array(
            rows.into_iter()
                .map(|mut row| {
                    if let Some(obj) = row.as_object_mut() {
                        obj.insert("active_layout".into(), json!(self.scene.active_layout));
                        obj.insert("space".into(), json!(space));
                    }
                    row
                })
                .collect(),
        )
    }
}

/// The layout the view of `cad.open` (and so `texts`, `entities`, `summary`) resolves
/// `layout_arg` to, in the shape `resolve_measure_layout_with_reason` returns.
fn view_layout_with_reason(
    doc: &acadrust::CadDocument,
    layout_arg: &str,
    states: &HashMap<String, crate::LayerState>,
) -> Result<PickedLayout, crate::CadError> {
    let (raw, _, _, summaries, reason) =
        crate::resolve_active_layout_with_reason(doc, layout_arg, states)
            .map_err(crate::CadError::runtime)?;
    let (tilemode_raw, ..) = crate::resolve_active_layout_with_reason(doc, "auto", states)
        .map_err(crate::CadError::runtime)?;
    let per_tilemode = summaries
        .iter()
        .find(|s| s.raw_name == tilemode_raw)
        .map(|s| s.name.clone());
    Ok((raw, reason, per_tilemode))
}

impl OpenDocHandle {
    pub(super) fn open(
        path: PathBuf,
        layout: String,
        auto_rotate: bool,
        include_hidden: bool,
    ) -> Result<Self, String> {
        let path_str = path.to_string_lossy().into_owned();
        let (cached, _, version) =
            crate::doc_loader::load_versioned_doc_for_layout(&path_str, &layout, None)
                .map_err(|e| e.to_string())?;
        let snapshot = if cached.doc.block_records.iter().any(crate::fidelity_ext::is_xref_block) {
            let token = crate::scene_ir::drawing_snapshot_version(&path)?;
            if !version.unchanged(&path) {
                return Err("InputChanged: drawing changed while resolving references".into());
            }
            token
        } else {
            version.token()
        };
        Ok(Self {
            snapshot,
            path,
            path_str,
            layout,
            auto_rotate,
            default_include_hidden: include_hidden,
            cached,
            version,
            lineage: Default::default(),
            picked_layouts: Default::default(),
            layout_block_handle: Default::default(),
        })
    }

    fn scene(&self, include_hidden: bool) -> Result<Arc<NormalizedScene>, String> {
        load_scene_snapshot_with_hidden(
            &self.path_str,
            &self.layout,
            self.auto_rotate,
            Some((&self.cached, self.version)),
            include_hidden,
        )
    }

    /// Scene for a method that takes its own `layout`, which wins over the one passed to
    /// `cad.open` (`null` counts as unset; any other non-string fails with `InvalidArgs`). With no
    /// `layout` of its own, `policy` decides what the open layout means:
    /// - `Measure` (`segments`, `duplicateSegments`, `segmentRelations`) takes off quantities like
    ///   `measure`, so `auto` picks Model whenever Model has visible entities instead of the
    ///   `$TILEMODE` sheet, whose viewports project one model line once per viewport at each
    ///   viewport's own scale (#1333, Scheme A, `resolve_measure_layout_with_reason`).
    /// - `View` (`loops`, `pointInLoop`) reads exactly the scene `texts`/`entities`/`dimensions`
    ///   read, so coordinates passed in (`bbox`, `x`/`y`) and returned (`vertices`, `bbox`,
    ///   `centroid`, `loop_index`) stay in one frame across methods of the same handle.
    ///
    /// Both name the layout they read on the result (`LayoutScene::stamp`).
    fn layout_scene(
        &self,
        opts: Option<&serde_json::Map<String, Value>>,
        include_hidden: bool,
        policy: LayoutPolicy,
    ) -> Result<LayoutScene, crate::CadError> {
        let layout_arg = match opts.and_then(|o| o.get("layout")) {
            None | Some(Value::Null) => self.layout.as_str(),
            Some(Value::String(s)) => s.as_str(),
            Some(_) => {
                return Err(crate::CadError::invalid_args(
                    "layout must be a string or null",
                ));
            }
        };
        let other_view;
        let cached = if layout_arg == self.layout {
            &self.cached
        } else {
            // A multi-page PDF decodes only the page its layout names, so another layout needs its
            // own load; a DWG or DXF hits the document cache. Both must be this handle's version.
            let (loaded, _, version) = crate::doc_loader::load_versioned_doc_for_layout(
                &self.path_str,
                layout_arg,
                Some(self.version),
            )?;
            if version != self.version {
                return Err(crate::CadError::input_changed("drawing changed since cad.open"));
            }
            other_view = loaded;
            &other_view
        };
        let key = (policy, layout_arg.to_owned());
        let memo = self.picked_layouts.lock().ok().and_then(|m| m.get(&key).cloned());
        let (layout, reason, per_tilemode) = match memo {
            Some(hit) => hit,
            None => {
                let states = cached.layer_states();
                let picked = match policy {
                    LayoutPolicy::Measure => {
                        crate::resolve_measure_layout_with_reason(&cached.doc, layout_arg, states)
                            .map_err(crate::CadError::runtime)?
                    }
                    LayoutPolicy::View => view_layout_with_reason(&cached.doc, layout_arg, states)?,
                };
                if let Ok(mut m) = self.picked_layouts.lock() {
                    m.insert(key, picked.clone());
                }
                picked
            }
        };
        crate::ensure_domain_hooks_registered();
        // `View` loads by the very argument `scene()` loads by, so it shares that scene's frame.
        let load_as = match policy {
            LayoutPolicy::Measure => layout.as_str(),
            LayoutPolicy::View => layout_arg,
        };
        let scene = cad_scene_ir::scene_ir::load_scene_snapshot_with_hidden(
            &self.path_str,
            load_as,
            self.auto_rotate,
            Some((cached, self.version)),
            include_hidden,
        )?;
        Ok(LayoutScene { scene, reason, per_tilemode })
    }

    /// Fill the view chosen in `cad.open(path, opts)` into a method's own options. An option given
    /// on the method call wins; `null` counts as not given. Of the path-based dispatchers only
    /// `query` reads `include_hidden`.
    fn with_open_defaults(
        &self,
        opts: Option<&serde_json::Map<String, Value>>,
    ) -> serde_json::Map<String, Value> {
        let mut merged = opts.cloned().unwrap_or_default();
        merged.retain(|_, v| !v.is_null());
        merged
            .entry("layout")
            .or_insert_with(|| Value::String(self.layout.clone()));
        merged
            .entry("no_rotate")
            .or_insert(Value::Bool(!self.auto_rotate));
        if !merged.contains_key("include_hidden_layers") {
            merged
                .entry("include_hidden")
                .or_insert(Value::Bool(self.default_include_hidden));
        }
        merged
    }

    /// Run a path-based dispatcher on the view of this handle. The request scope makes a
    /// multi-page PDF decode the page named by `layout` instead of the first one.
    fn dispatch_in_view<T>(
        &self,
        opts: Option<&serde_json::Map<String, Value>>,
        dispatch: impl FnOnce(&serde_json::Map<String, Value>) -> T,
    ) -> T {
        let view = self.with_open_defaults(opts);
        let layout = view.get("layout").and_then(Value::as_str).unwrap_or("auto");
        crate::with_request_layout_snapshot(&self.path_str, layout, || dispatch(&view))
    }

    pub(super) fn open_trace_summary(&self) -> String {
        let layer_states = self.cached.layer_states();
        let (vis_cnt, raw_cnt) = self
            .top_level_space_entities()
            .map(|v| {
                let vis = v
                    .iter()
                    .filter(|e| cad_scene_ir::doc_loader::entity_is_visible(e, layer_states))
                    .count();
                (vis, v.len())
            })
            .unwrap_or((0, 0));
        format!(
            "{} vis={} layers={} raw={}",
            self.layout,
            vis_cnt,
            self.cached.doc.layers.len(),
            raw_cnt
        )
    }

    fn dispatch_geometry_query(
        &self,
        method: &str,
        opts: Option<&serde_json::Map<String, Value>>,
        include_hidden: bool,
    ) -> Result<Value, crate::CadError> {
        let layers: HashSet<String> =
            parse_string_list(opts.and_then(|o| o.get("layer").or_else(|| o.get("layers"))))
                .into_iter()
                .map(|s| s.to_ascii_lowercase())
                .collect();
        match method {
            // Both list what the active layout shows, by the same top-level entities as
            // `entities()` and `summary()`, never the whole drawing database.
            "dimensions" => {
                let sc = self.scene(include_hidden).map_err(crate::CadError::runtime)?;
                let own = self
                    .top_level_space_entities()
                    .map_err(crate::CadError::runtime)?;
                let placements = layout_placements(
                    &self.cached.doc,
                    &own,
                    &sc,
                    sc.entities
                        .iter()
                        .filter(|e| e.etype.eq_ignore_ascii_case("DIMENSION"))
                        .map(|e| (e.source_document_id, e.handle, e.space.as_str(), e.bbox)),
                );
                Ok(Value::Array(extract_dimensions(
                    &self.cached.doc,
                    &placements,
                    &sc,
                    &layers,
                    include_hidden,
                )))
            }
            "inserts" => {
                let sc = self.scene(include_hidden).map_err(crate::CadError::runtime)?;
                let block = opts
                    .and_then(|o| o.get("block").or_else(|| o.get("block_name")))
                    .and_then(Value::as_str);
                let own = self
                    .top_level_space_entities()
                    .map_err(crate::CadError::runtime)?;
                let placements = layout_placements(
                    &self.cached.doc,
                    &own,
                    &sc,
                    sc.block_instances
                        .iter()
                        .map(|r| (r.source_document_id, r.handle, r.space.as_str(), r.bbox)),
                );
                Ok(Value::Array(extract_inserts(
                    &self.cached.doc,
                    &self.path,
                    &placements,
                    &sc,
                    &InsertFilter {
                        block,
                        layers: &layers,
                        include_hidden,
                    },
                )))
            }
            "segments" => {
                let view = self.layout_scene(opts, include_hidden, LayoutPolicy::Measure)?;
                let segs = extract_segments(&view.scene, &layers);
                Ok(view.stamp_rows(segs.iter().map(|s| s.to_json()).collect()))
            }
            "duplicateSegments" => {
                let view = self.layout_scene(opts, include_hidden, LayoutPolicy::Measure)?;
                let tol = opts.and_then(|o| o.get("tol")).and_then(Value::as_f64);
                let segs = extract_segments(&view.scene, &layers);
                Ok(view.stamp_rows(find_duplicate_segments(
                    &segs,
                    tol,
                    scene_bbox(&view.scene),
                )))
            }
            "segmentRelations" => {
                let view = self.layout_scene(opts, include_hidden, LayoutPolicy::Measure)?;
                let mut out = super::segment_relations::eval_segment_relations(&view.scene, opts)?;
                view.stamp(&mut out);
                Ok(out)
            }
            "viewports" => {
                let lay = opts
                    .and_then(|o| o.get("layout"))
                    .and_then(Value::as_str)
                    .unwrap_or(&self.layout);
                let vps = crate::scene_ir::extract_paperspace_viewports(&self.cached.doc, lay)?;
                serde_json::to_value(vps).map_err(|e| crate::CadError::runtime(e.to_string()))
            }
            _ => Err(crate::CadError::invalid_args(format!(
                "unsupported geometry query '{method}'"
            ))),
        }
    }

    pub(super) fn call_method(
        &self,
        method: &str,
        args: &[Value],
        workspace: Option<&Path>,
    ) -> Result<Value, String> {
        let resolve_path = |raw: &str| resolve_relative(workspace, raw);
        let opts = match method {
            "inspect" | "query" | "measure" | "audit" => {
                super::count_options::options_object(args.first(), "opts")?
            }
            _ => args.first().and_then(Value::as_object),
        };
        let include_hidden = opts
            .and_then(|o| o.get("include_hidden").or_else(|| o.get("include_hidden_layers")))
            .and_then(Value::as_bool)
            .unwrap_or(self.default_include_hidden);

        match method {
            "summary" => self.method_summary(opts),
            "hiddenLayers" => {
                let sc = self.scene(false)?;
                serde_json::to_value(sc.hidden_layer_summary()).map_err(|e| e.to_string())
            }
            "snapshotVersion" => Ok(Value::String(self.snapshot.clone())),
            "entities" => {
                let include_points = include_points(opts)?;
                if opts
                    .and_then(|o| o.get("expand_blocks"))
                    .and_then(Value::as_bool)
                    == Some(false)
                {
                    self.method_raw_entities(opts, include_hidden)
                } else {
                    self.method_entities(opts, include_hidden, include_points)
                }
            }
            "rawEntities" => self.method_raw_entities(opts, include_hidden),
            "lineage" => self.lineage()?
                .lookup(&self.cached.doc, opts).map_err(String::from),
            "texts" => self.method_texts(opts, include_hidden),
            "dimensions" | "inserts" | "segments" | "duplicateSegments" | "segmentRelations"
            | "viewports" => self
                .dispatch_geometry_query(method, opts, include_hidden)
                .map_err(|e| e.to_string()),
            "loops" => self.method_loops(opts),
            "pointInLoop" => self.method_point_in_loop(args),
            "decompile" => self.method_decompile_opts(include_hidden, opts),
            "decompileIR" => self.method_decompile_ir(include_hidden),
            "inspect" => self.dispatch_in_view(opts, |o| super::call_inspect_in_process(&self.path_str, Some(o))),
            "query" => self.dispatch_in_view(opts, |o| super::call_query_in_process(&self.path_str, Some(o))),
            "measure" => self.dispatch_in_view(opts, |o| {
                super::call_measure_in_process(&self.path_str, Some(o), workspace)
            }),
            "audit" => self.dispatch_in_view(opts, |o| super::call_audit_in_process(&self.path_str, Some(o))),
            "render" => {
                let out_raw = args
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| "InvalidArgs: render(out, opts?) requires output path".to_owned())?;
                let out_path = resolve_path(out_raw)?;
                let r_opts = super::count_options::options_object(args.get(1), "opts")?;
                self.dispatch_in_view(r_opts, |o| {
                    super::render_call::call_render_in_process(&self.path_str, &out_path.to_string_lossy(), Some(o))
                })
            }
            "saveAs" => {
                let out_raw = args
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| "InvalidArgs: saveAs(outPath, opts?) requires output path".to_owned())?;
                let out_path = resolve_path(out_raw)?;
                let s_opts = super::count_options::options_object(args.get(1), "opts")?;
                super::pdf_import::save_doc_as_in_process(self, &out_path, s_opts)
            }
            "annotate" => {
                let out_raw = args
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| "InvalidArgs: annotate(out, notes, opts?) requires output path".to_owned())?;
                let notes_val = args
                    .get(1)
                    .ok_or_else(|| "InvalidArgs: annotate(out, notes, opts?) requires notes array".to_owned())?;
                let out_path = resolve_path(out_raw)?;
                let a_opts = super::count_options::options_object(args.get(2), "opts")?;
                self.dispatch_in_view(a_opts, |o| {
                    super::call_note_in_process(&self.path_str, &out_path.to_string_lossy(), notes_val, Some(o))
                })
            }
            _ => Err(format!(
                "TypeError: DrawingDoc has no method '{method}'. Available methods: summary, hiddenLayers, snapshotVersion, entities, rawEntities, lineage, texts, dimensions, inserts, loops, pointInLoop, segments, duplicateSegments, segmentRelations, viewports, decompile, decompileIR, beginEdit, inspect, query, measure, audit, render, saveAs, annotate (call cad.help('DrawingDoc') for signatures)"
            )),
        }
    }

    fn method_decompile_opts(
        &self,
        include_hidden: bool,
        opts: Option<&serde_json::Map<String, Value>>,
    ) -> Result<Value, String> {
        let decompile_opts = DecompileOpts {
            include_hidden,
            include_entities: opts
                .and_then(|o| o.get("include_entities"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
            include_code: opts
                .and_then(|o| o.get("include_code"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
        };
        let sc = self.scene(decompile_opts.include_hidden)?;
        Ok(decompile_document_with_opts(
            &self.cached.doc,
            &sc,
            &self.snapshot,
            decompile_opts,
        ))
    }

    fn method_decompile_ir(&self, include_hidden: bool) -> Result<Value, String> {
        let sc = self.scene(include_hidden)?;
        let decompiled =
            decompile_document(&self.cached.doc, &sc, &self.snapshot, include_hidden);
        let entities = decompiled
            .get("entities")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        Ok(super::construction_ir::lift_entities_to_ir(
            entities,
            &sc.units.name,
        ))
    }

    fn top_level_space_entities(&self) -> Result<Vec<&acadrust::EntityType>, String> {
        let ents = if let Some(&br_h) = self.layout_block_handle.get() {
            crate::layout_entities(&self.cached.doc, br_h)
        } else {
            let layer_states = self.cached.layer_states();
            let (_raw_layout, br_h, ents, _summaries) =
                crate::resolve_active_layout(&self.cached.doc, &self.layout, layer_states)?;
            let _ = self.layout_block_handle.set(br_h);
            ents
        };
        Ok(ents
            .into_iter()
            .filter(|e| {
                !matches!(
                    **e,
                    acadrust::EntityType::Block(_)
                        | acadrust::EntityType::BlockEnd(_)
                        | acadrust::EntityType::Seqend(_)
                        | acadrust::EntityType::AttributeEntity(_)
                )
            })
            .collect())
    }

    fn method_summary(
        &self,
        opts: Option<&serde_json::Map<String, Value>>,
    ) -> Result<Value, String> {
        let include_frames = opts
            .and_then(|o| o.get("include_frames"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let layer_states = self.cached.layer_states();
        let (active_layout, _br_h, top_ents, layout_summaries) =
            crate::resolve_active_layout(&self.cached.doc, &self.layout, layer_states)?;
        let layouts_out: Vec<Value> = layout_summaries
            .iter()
            .map(|ls| {
                json!({
                    "name": ls.name,
                    "raw_name": ls.raw_name,
                    "entities": ls.entities,
                    "annotations": ls.annotations,
                    "direct_native_tables": ls.direct_native_tables,
                })
            })
            .collect();
        let canon_layers = canonical_layer_map(&self.cached.doc);
        let mut ctx = FastSummaryWalk::new(&self.cached.doc, layer_states, &canon_layers);
        for &e in &top_ents {
            ctx.visit_top_level(e);
        }
        let layers_out = build_summary_layers(&self.cached.doc, layer_states, &ctx);
        let blocks_out: Vec<Value> = ctx
            .block_counts
            .into_iter()
            .map(|(name, count)| json!({ "name": name, "count": count }))
            .collect();
        // `[0, 0, 0, 0]` would read as a real extent at the origin, so report why there is none.
        let (bbox, bbox_unavailable_reason) =
            match crate::drawing::session::fast_visible_layout_extents(
                &self.cached.doc,
                &active_layout,
                &top_ents,
                layer_states,
            ) {
                Ok(extents) => (json!(extents), Value::Null),
                Err(reason) => (Value::Null, Value::String(reason)),
            };
        let units = crate::scene_ir::resolve_drawing_units(&self.cached.doc);
        let frame_count = if include_frames {
            Value::from(
                crate::batch_frames::detect_frames_rs(&self.path_str, &self.layout, self.auto_rotate)
                    .map(|f| f.frame_count)
                    .unwrap_or(0),
            )
        } else {
            Value::Null
        };

        Ok(json!({
            "path": self.path_str,
            "layout": active_layout,
            "units": units.name,
            "insunits_code": self.cached.doc.header.insertion_units,
            "bbox": bbox,
            "bbox_unavailable_reason": bbox_unavailable_reason,
            "visible_entity_count": ctx.visible_entity_count,
            "hidden_layer_entity_count": ctx.hidden_layer_entity_count,
            "hidden_by_layer": ctx.hidden_by_layer,
            "raw_top_level_entity_count": ctx.raw_top_level_entity_count,
            "raw_top_level_hidden_count": ctx.raw_top_level_hidden_count,
            "layers": layers_out,
            "blocks": blocks_out,
            "layouts": layouts_out,
            "frame_count": frame_count,
            "frames_computed": include_frames,
        }))
    }

    fn lineage(&self) -> Result<&Index, crate::CadError> {
        self.lineage.get_or_init(|| Index::for_read(&self.cached.doc, self.version))
            .as_ref().map_err(Clone::clone)
    }

    fn method_raw_entities(
        &self,
        opts: Option<&serde_json::Map<String, Value>>,
        include_hidden: bool,
    ) -> Result<Value, String> {
        let PageCursor { mut offset, limit } = super::page_cursor(opts, DEFAULT_DOC_LIMIT)?;
        let layer_states = self.cached.layer_states();
        let lineage = match opts.and_then(|o| o.get("lineage")) {
            None | Some(Value::Bool(false)) => None,
            Some(Value::Bool(true)) => Some(self.lineage()?),
            _ => return Err("InvalidArgs: lineage must be boolean".into()),
        };
        let decode_ctx =
            crate::decode_ctx::DocDecodeCtx::from_doc(&self.cached.doc, Some(self.path.as_path()));
        let layers: HashSet<String> = parse_string_list(
            opts.and_then(|o| o.get("layer").or_else(|| o.get("layers"))),
        )
        .into_iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
        let etypes: HashSet<String> = parse_string_list(
            opts.and_then(|o| o.get("type").or_else(|| o.get("types"))),
        )
        .into_iter()
        .map(|s| s.to_ascii_uppercase())
        .collect();
        // One filter, so one index, for the whole listing: each unindexed lookup of an
        // INSERT without an extension dictionary walked every object of the drawing.
        let block_filter = opts
            .and_then(|o| o.get("block").or_else(|| o.get("block_name")))
            .and_then(Value::as_str)
            .map(crate::BlockNameFilter::new);
        let mut rows = Vec::new();
        for e in self.top_level_space_entities()? {
            let c = e.common();
            let raw_layer = if c.layer.is_empty() { "0" } else { c.layer.as_str() };
            let ls = layer_states.get(&raw_layer.to_ascii_lowercase());
            let layer_hidden = ls.is_some_and(|s| !s.visible);
            let layer_frozen = ls.is_some_and(|s| s.frozen);
            if (c.invisible || layer_hidden) && !include_hidden {
                continue;
            }
            let canon_layer = ls.map_or(raw_layer, |s| s.canonical_name.as_str());
            if !layers.is_empty() && !layers.contains(&canon_layer.to_ascii_lowercase()) {
                continue;
            }
            let etype = cad_kernel::dxftype_name(e);
            if !etypes.is_empty() {
                let any_text_hit = etypes.contains("ANY_TEXT")
                    && matches!(
                        etype,
                        "TEXT" | "MTEXT" | "ATTDEF" | "ATTRIB" | "MULTILEADER" | "DIMENSION"
                    );
                if !any_text_hit && !etypes.contains(etype) {
                    continue;
                }
            }
            let ins_opt = cad_kernel::as_insert(e);
            if let Some(filter) = &block_filter {
                let Some(ins) = ins_opt else {
                    continue;
                };
                if !filter.matches(&self.cached.doc, ins) {
                    continue;
                }
            }

            if offset > 0 {
                offset -= 1;
                continue;
            }

            let mut map = serde_json::Map::new();
            map.insert("handle".into(), json!(format!("{:X}", c.handle.value())));
            if let Some(index) = &lineage {
                map.insert("lineage".into(), index.summary(c));
            }
            map.insert("type".into(), json!(etype));
            map.insert("layer".into(), json!(canon_layer));
            map.insert("layer_hidden".into(), json!(layer_hidden));
            map.insert("layer_frozen".into(), json!(layer_frozen));
            map.insert(
                "color".into(),
                json!(crate::doc_loader::entity_aci_rs(e, layer_states)),
            );
            if let Some(ins) = ins_opt {
                map.insert("block_name".into(), json!(ins.block_name));
            }
            let text_opt = match e {
                acadrust::EntityType::Text(t) => Some(decode_ctx.decode_text(&t.value, "")),
                // Tokenize the MTEXT first: decoding `\U+` over the raw string would turn the
                // `U+0041` after an escaped backslash into a format code (#1032).
                acadrust::EntityType::MText(m) => Some(decode_ctx.strip_mtext(&m.value, "")),
                acadrust::EntityType::AttributeDefinition(a) => {
                    Some(decode_ctx.decode_text(&a.default_value, ""))
                }
                acadrust::EntityType::Dimension(d) => {
                    let raw = d.base().text.trim();
                    if raw.is_empty() {
                        None
                    } else {
                        Some(decode_ctx.decode_text(raw, ""))
                    }
                }
                _ => None,
            };
            if let Some(txt) = text_opt {
                map.insert("text".into(), json!(txt));
            }
            rows.push(Value::Object(map));
            if limit != 0 && rows.len() >= limit {
                break;
            }
        }
        Ok(Value::Array(rows))
    }

    fn method_entities(
        &self,
        opts: Option<&serde_json::Map<String, Value>>,
        include_hidden: bool,
        include_points: bool,
    ) -> Result<Value, String> {
        let cursor = super::page_cursor(opts, DEFAULT_DOC_LIMIT)?;
        let sc = self.scene(include_hidden)?;
        let layers = parse_string_list(opts.and_then(|o| o.get("layer").or_else(|| o.get("layers"))));
        let etypes = parse_string_list(opts.and_then(|o| o.get("type").or_else(|| o.get("types"))));
        crate::scene_ir::validate_entity_types(&sc, &etypes)?;
        let block = opts
            .and_then(|o| o.get("block").or_else(|| o.get("block_name")))
            .and_then(Value::as_str);
        let bbox = parse_bbox_opt(opts.and_then(|o| o.get("bbox")))?;
        let text_pat = opts.and_then(|o| o.get("text")).and_then(Value::as_str);
        let is_regex = opts
            .and_then(|o| o.get("regex"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let filter = SceneQueryFilter {
            bbox,
            layers: &layers,
            etypes: &etypes,
            block_name: block,
            text_filter: text_pat.map(|p| (p, is_regex)),
            include_occluded: include_occluded(opts),
            include_hidden_layers: include_hidden,
        };
        let res = crate::scene_ir::query_scene_entities_in_scene_with_opts(
            &sc,
            &filter,
            cursor,
            true,
        )?;
        let rows: Vec<Value> = res
            .entities
            .iter()
            .map(|e| entity_to_rich_json(e, &self.cached.doc, &sc, include_points))
            .collect();
        Ok(Value::Array(rows))
    }

    fn method_texts(
        &self,
        opts: Option<&serde_json::Map<String, Value>>,
        include_hidden: bool,
    ) -> Result<Value, String> {
        let cursor = super::page_cursor(opts, DEFAULT_DOC_LIMIT)?;
        let sc = self.scene(include_hidden)?;
        let layers = parse_string_list(opts.and_then(|o| o.get("layer").or_else(|| o.get("layers"))));
        let regex_pat = opts.and_then(|o| o.get("regex")).and_then(Value::as_str);
        let etypes = vec!["ANY_TEXT".to_owned()];
        let filter = SceneQueryFilter {
            bbox: parse_bbox_opt(opts.and_then(|o| o.get("bbox")))?,
            layers: &layers,
            etypes: &etypes,
            block_name: None,
            text_filter: regex_pat.map(|p| (p, true)),
            include_occluded: include_occluded(opts),
            include_hidden_layers: include_hidden,
        };
        let res = crate::scene_ir::query_scene_entities_in_scene_with_opts(
            &sc,
            &filter,
            cursor,
            true,
        )?;
        let rows: Vec<Value> = res
            .entities
            .iter()
            .map(|e| {
                let (x, y) = e
                    .text_anchor()
                    .map(|p| (p[0], p[1]))
                    .unwrap_or((e.bbox[0], e.bbox[1]));
                let layer_hidden = include_hidden && sc.is_layer_hidden(&e.layer);
                let layer_frozen = include_hidden && sc.is_layer_frozen(&e.layer);
                json!({
                    "handle": e.handle_hex,
                    "type": e.etype,
                    "layer": e.layer,
                    "layer_hidden": layer_hidden,
                    "layer_frozen": layer_frozen,
                    "text": e.text.as_deref().unwrap_or(""),
                    "x": x,
                    "y": y,
                    "height": e.height,
                    "rotation": e.rotation_deg,
                    "bbox": e.bbox,
                })
            })
            .collect();
        Ok(Value::Array(rows))
    }

    fn method_loops(&self, opts: Option<&serde_json::Map<String, Value>>) -> Result<Value, String> {
        // `bbox` and every returned coordinate are in the frame of `texts` on this handle.
        let view = self.layout_scene(opts, false, LayoutPolicy::View).map_err(String::from)?;
        let layers = parse_string_list(opts.and_then(|o| o.get("layer").or_else(|| o.get("layers"))));
        let bbox = parse_bbox_opt(opts.and_then(|o| o.get("bbox")))?;
        let gap_tol = opts.and_then(|o| o.get("gap_tol")).and_then(Value::as_f64);
        let min_area = opts
            .and_then(|o| o.get("min_area"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let res = extract_closed_loops_in_scene_with_all_opts(
            &view.scene,
            &layers,
            bbox,
            min_area,
            true,
            0,
            false,
            gap_tol,
            false,
        );
        let confidence = res.area_m2_confidence;
        let scale_source = res.scale_source;
        let unavailable_reason = res.area_m2_unavailable_reason;
        let rows: Vec<Value> = res
            .loops
            .into_iter()
            .enumerate()
            .map(|(index, lp)| {
                let mut row = json!({
                    "index": index,
                    "layer": lp.layer,
                    "area": lp.area,
                    "area_m2": lp.area_m2,
                    "area_m2_confidence": confidence,
                    "scale_source": scale_source,
                    "perimeter": lp.perimeter,
                    "bbox": lp.bbox,
                    "centroid": lp.centroid,
                    "vertices": lp.vertices,
                });
                if let (Some(reason), Some(obj)) = (&unavailable_reason, row.as_object_mut()) {
                    obj.insert("area_m2_unavailable_reason".into(), json!(reason));
                }
                row
            })
            .collect();
        Ok(view.stamp_rows(rows))
    }

    fn method_point_in_loop(&self, args: &[Value]) -> Result<Value, String> {
        let x = args
            .first()
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .ok_or_else(|| "InvalidArgs: pointInLoop(x, y, opts?) requires finite x".to_owned())?;
        let y = args
            .get(1)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .ok_or_else(|| "InvalidArgs: pointInLoop(x, y, opts?) requires finite y".to_owned())?;
        let opts = args.get(2).and_then(Value::as_object);
        let layers = parse_string_list(opts.and_then(|o| o.get("layer").or_else(|| o.get("layers"))));
        let gap_tol = opts.and_then(|o| o.get("gap_tol")).and_then(Value::as_f64);
        // Same scene as `loops` and `texts`, so a point read off `texts` is tested in its own
        // frame and `loop_index` points into what `loops` returns.
        let view = self.layout_scene(opts, false, LayoutPolicy::View).map_err(String::from)?;
        let res = extract_closed_loops_in_scene_with_all_opts(
            &view.scene,
            &layers,
            None,
            0.0,
            true,
            0,
            false,
            gap_tol,
            false,
        );
        // Prefer the smallest enclosing loop (innermost room) when loops are nested.
        let mut best: Option<(usize, f64)> = None;
        for (idx, lp) in res.loops.iter().enumerate() {
            if x < lp.bbox[0] - 1e-6
                || x > lp.bbox[2] + 1e-6
                || y < lp.bbox[1] - 1e-6
                || y > lp.bbox[3] + 1e-6
            {
                continue;
            }
            if point_in_polygon(x, y, &lp.vertices) {
                match best {
                    None => best = Some((idx, lp.area)),
                    Some((_, best_area)) if lp.area < best_area => best = Some((idx, lp.area)),
                    _ => {}
                }
            }
        }
        let mut out = match best {
            Some((idx, area)) => json!({
                "inside": true,
                "loop_index": idx,
                "area": area,
            }),
            None => json!({
                "inside": false,
                "loop_index": Value::Null,
                "area": Value::Null,
            }),
        };
        view.stamp(&mut out);
        Ok(out)
    }
}

pub(super) fn resolve_relative(workspace: Option<&Path>, raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("InvalidArgs: path must not be empty".to_owned());
    }
    let p = Path::new(raw);
    let Some(ws) = workspace else {
        return Ok(p.to_path_buf());
    };
    let ws_canon = std::fs::canonicalize(ws).map_err(|e| {
        format!(
            "SecurityError: workspace directory '{}' cannot be resolved: {e}",
            ws.display()
        )
    })?;
    // The same resolver as the MCP output sandbox: every symbolic link, dangling or looping
    // ones included, is followed before `..` applies, so both existing files and paths still
    // to be written are checked where they really land.
    let resolved = cad_runtime::path_policy::resolve_real_path(p, &ws_canon, 0).map_err(|e| {
        format!("SecurityError: path '{raw}' cannot be resolved inside the workspace: {}", e.message())
    })?;
    if !resolved.starts_with(&ws_canon) {
        return Err(format!(
            "SecurityError: path '{}' escapes workspace boundary",
            raw
        ));
    }
    Ok(resolved)
}

#[cfg(test)]
mod region_opts_tests {
    use super::RegionOpts;
    use serde_json::{json, Map, Value};

    /// None of these cases may read a drawing: any lookup of this path fails.
    const NO_FILE: &str = "/nonexistent/issue-1408/drawing.dwg";

    fn parse(v: Value) -> Result<RegionOpts, crate::CadError> {
        let map: Map<String, Value> = v.as_object().cloned().expect("object");
        RegionOpts::parse(Some(&map))
    }

    #[test]
    fn absent_or_null_region_is_no_filter() {
        for region in [RegionOpts::parse(None).unwrap(), parse(json!({})).unwrap(),
            parse(json!({"bbox": null, "norm": null})).unwrap()]
        {
            assert!(!region.is_some(), "{region:?}");
            assert_eq!(region.resolve(NO_FILE, "auto", true).unwrap(), None);
            assert_eq!(region.resolve_for_measure(NO_FILE, "auto", true).unwrap(), None);
        }
    }

    /// #1408: `norm` is read, not dropped; a malformed one is refused and named.
    #[test]
    fn malformed_norm_is_refused_and_named() {
        for bad in [json!([0, 0, 1]), json!([0, 0, 1, 1, 1]), json!([0, 0, "1", 1]), json!(true),
            json!({"u0": 0})]
        {
            let err = parse(json!({"norm": bad.clone()}))
                .expect_err("malformed norm accepted")
                .to_string();
            assert!(err.contains("norm") && !err.contains("bbox"), "{bad}: {err}");
        }
        assert!(parse(json!({"norm": "0,0,x,1"})).is_err());
        assert!(parse(json!({"norm": "0,0,1"})).is_err());
        let region = parse(json!({"norm": "0, 0, 0.5, 0.5"})).unwrap();
        assert!(region.is_some());
        assert_eq!(region.norm, Some([0.0, 0.0, 0.5, 0.5]));
    }

    /// Out-of-range and degenerate fractions fail the CLI's `--norm` check before any drawing
    /// is opened, instead of falling back to the whole sheet.
    #[test]
    fn out_of_range_or_degenerate_norm_is_refused_before_reading() {
        for bad in [[0.0, 0.0, 2.0, 0.5], [-0.1, 0.0, 0.5, 0.5], [0.5, 0.5, 0.5, 0.9],
            [0.1, 0.4, 0.9, 0.4]]
        {
            let region = parse(json!({ "norm": bad })).unwrap();
            let err = region.resolve(NO_FILE, "Model", true).expect_err("bad norm accepted");
            assert!(err.to_string().contains("norm"), "{bad:?}: {err}");
        }
    }

    /// A norm covering the whole sheet is no filter, as `--norm 0,0,1,1` is on the CLI.
    #[test]
    fn whole_sheet_norm_is_no_filter() {
        for whole in [[0.0, 0.0, 1.0, 1.0], [1.0, 1.0, 0.0, 0.0]] {
            let region = parse(json!({ "norm": whole })).unwrap();
            assert!(region.is_some());
            assert_eq!(region.resolve(NO_FILE, "Model", true).unwrap(), None, "{whole:?}");
        }
    }

    /// An explicit world `bbox` wins over `norm`, as it does for `--bbox` with `--norm`.
    #[test]
    fn explicit_bbox_wins_over_norm() {
        let region = parse(json!({"bbox": [-5, 2, 30.5, 40], "norm": [0, 0, 0.5, 0.5]})).unwrap();
        let expected = Some([-5.0, 2.0, 30.5, 40.0]);
        assert_eq!(region.resolve(NO_FILE, "auto", true).unwrap(), expected);
        assert_eq!(region.resolve_for_measure(NO_FILE, "auto", true).unwrap(), expected);
    }

    /// Review of #1484: one box cannot be projected from every layout at once. A partial norm
    /// with `layout: "all"` is refused before any drawing is read (in any letter case); a
    /// whole-sheet one stays no filter, a bad one keeps its own error, and a bbox still wins.
    #[test]
    fn partial_norm_on_all_layouts_is_refused_for_measure_and_audit() {
        for layout in ["all", "ALL", "All"] {
            for partial in [json!([0, 0, 0.5, 0.5]), json!("0.25,0,1,1"), json!([1, 1, 0, 0.5])] {
                let region = parse(json!({ "norm": partial })).unwrap();
                let err = region
                    .resolve_for_measure(NO_FILE, layout, true)
                    .expect_err("partial norm projected onto every layout at once")
                    .to_string();
                assert!(err.contains("norm") && err.contains("single layout"), "{layout}: {err}");
            }
            for whole in [json!([0, 0, 1, 1]), json!([1, 1, 0, 0]), json!([-0.0, 0, 1, 1])] {
                let region = parse(json!({ "norm": whole })).unwrap();
                assert_eq!(region.resolve_for_measure(NO_FILE, layout, true).unwrap(), None);
            }
            let bad = parse(json!({ "norm": [0, 0, 2, 0.5] })).unwrap();
            let err = bad.resolve_for_measure(NO_FILE, layout, true).unwrap_err().to_string();
            assert!(err.contains("norm") && !err.contains("single layout"), "{err}");
            let both = parse(json!({"bbox": [1, 2, 3, 4], "norm": [0, 0, 0.5, 0.5]})).unwrap();
            assert_eq!(
                both.resolve_for_measure(NO_FILE, layout, true).unwrap(),
                Some([1.0, 2.0, 3.0, 4.0])
            );
        }
    }

    /// `cad.audit(path, {layout: "all", norm})` fails with that refusal instead of auditing
    /// a region projected from the combined extent.
    #[test]
    fn script_audit_refuses_partial_norm_on_all_layouts() {
        let opts = json!({"layout": "all", "norm": [0, 0, 0.5, 0.5]});
        let err = super::super::call_audit_in_process(NO_FILE, opts.as_object())
            .expect_err("audit projected a norm onto every layout at once");
        assert!(err.contains("norm") && err.contains("single layout"), "{err}");
    }

    /// A partial norm has to be projected onto the drawing, so it can never resolve to "no
    /// filter" without reading one.
    #[test]
    fn partial_norm_needs_the_drawing() {
        let region = parse(json!({"norm": [0, 0, 0.5, 0.5]})).unwrap();
        assert!(region.resolve(NO_FILE, "Model", true).is_err());
        assert!(region.resolve_for_measure(NO_FILE, "auto", true).is_err());
    }
}

#[cfg(test)]
#[cfg(unix)]
mod workspace_path_tests {
    use super::resolve_relative;
    use crate::compiler_host::{eval_cad_script, CompilerEvalOpts};
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    /// `<tmp>/ws` is the workspace; `<tmp>/outside` and `<tmp>/.maiyulao-context.toml` are not.
    fn sandbox() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let top = fs::canonicalize(dir.path()).expect("canonical tempdir");
        let ws = top.join("ws");
        fs::create_dir_all(ws.join("sub")).unwrap();
        fs::create_dir_all(top.join("outside")).unwrap();
        (dir, top, ws)
    }

    #[test]
    fn dangling_symlinks_out_of_the_workspace_are_refused() {
        let (_dir, top, ws) = sandbox();
        // Neither target exists, so `exists()` on either link is false.
        symlink(top.join("outside/new.dxf"), ws.join("dangling.dxf")).unwrap();
        symlink(top.join("outside/missing"), ws.join("dangling_dir")).unwrap();
        for raw in ["dangling.dxf", "dangling_dir/out.dxf", "sub/../../outside/a.dxf", "../outside/a.dxf"] {
            let err = resolve_relative(Some(ws.as_path()), raw).expect_err(raw);
            assert!(err.starts_with("SecurityError:") && err.contains("escapes workspace"), "{raw}: {err}");
        }
        let abs = top.join("outside/a.dxf");
        let err = resolve_relative(Some(ws.as_path()), &abs.to_string_lossy()).unwrap_err();
        assert!(err.starts_with("SecurityError:"), "{err}");
    }

    #[test]
    fn symlink_loops_are_refused() {
        let (_dir, _top, ws) = sandbox();
        symlink(ws.join("loop_b"), ws.join("loop_a")).unwrap();
        symlink(ws.join("loop_a"), ws.join("loop_b")).unwrap();
        let err = resolve_relative(Some(ws.as_path()), "loop_a/x.dxf").unwrap_err();
        assert!(err.starts_with("SecurityError:") && err.contains("symbolic link"), "{err}");
    }

    #[test]
    fn paths_inside_the_workspace_still_resolve() {
        let (_dir, _top, ws) = sandbox();
        fs::write(ws.join("sub/a.dxf"), b"x").unwrap();
        symlink(ws.join("sub"), ws.join("alias")).unwrap();
        symlink(ws.join("sub/later.dxf"), ws.join("dangling_inside.dxf")).unwrap();
        let cases = [
            ("sub/a.dxf", ws.join("sub/a.dxf")),
            ("alias/a.dxf", ws.join("sub/a.dxf")),
            ("sub/new/out.dxf", ws.join("sub/new/out.dxf")),
            ("sub/missing/../b.dxf", ws.join("sub/b.dxf")),
            ("dangling_inside.dxf", ws.join("sub/later.dxf")),
        ];
        for (raw, want) in cases {
            assert_eq!(resolve_relative(Some(ws.as_path()), raw).unwrap(), want, "{raw}");
        }
        // Without a workspace the path is passed through untouched.
        assert_eq!(resolve_relative(None, "../x.dxf").unwrap(), PathBuf::from("../x.dxf"));
        assert!(resolve_relative(Some(ws.as_path()), "  ").unwrap_err().starts_with("InvalidArgs:"));
    }

    /// `cad.measure` / `DrawingDoc.measure` (plain and rooms mode) read a `context` file only
    /// inside the workspace, and never discover a `.maiyulao-context.toml` above it.
    #[test]
    fn measure_context_stays_inside_the_workspace() {
        let (_dir, top, ws) = sandbox();
        // Unreadable on purpose: reading either file would fail the call with a parse error.
        let bad = "this is = not [ a rule pack";
        fs::write(top.join(".maiyulao-context.toml"), bad).unwrap();
        let outside = top.join("outside/ctx.toml");
        fs::write(&outside, bad).unwrap();
        symlink(&outside, ws.join("link.toml")).unwrap();
        symlink(top.join("outside/none.toml"), ws.join("dangling.toml")).unwrap();
        fs::write(ws.join("ctx.json"), r#"{"base_unit":"mm"}"#).unwrap();
        let opts = CompilerEvalOpts { workspace: Some(ws.clone()), ..CompilerEvalOpts::default() };
        let refused = [
            outside.to_string_lossy().into_owned(),
            "../outside/ctx.toml".to_owned(),
            "link.toml".to_owned(),
            "dangling.toml".to_owned(),
        ];
        let script = format!(
            r#"
const d = new cad.Drawing({{ units: "mm" }});
d.line(0, 0, 100, 0); d.line(100, 0, 100, 50); d.line(100, 50, 0, 50); d.line(0, 50, 0, 0);
d.save("plan.dxf");
const err = (f) => {{ try {{ f(); return ""; }} catch (e) {{ return String(e.code) + ":" + String(e.message); }} }};
const refused = {refused};
const doc = cad.open("plan.dxf", {{ layout: "Model", auto_rotate: false }});
const out = {{
  plain: err(() => cad.measure("plan.dxf", {{ layout: "Model" }})),
  inline: err(() => cad.measure("plan.dxf", {{ layout: "Model", context: {{ base_unit: "mm" }} }})),
  inside: err(() => cad.measure("plan.dxf", {{ layout: "Model", context: "ctx.json" }})),
  docInside: err(() => doc.measure({{ context: "ctx.json" }})),
  module: refused.map((c) => err(() => cad.measure("plan.dxf", {{ layout: "Model", context: c }}))),
  doc: refused.map((c) => err(() => doc.measure({{ context: c }}))),
  rooms: refused.map((c) => err(() => cad.measure("plan.dxf", {{ layout: "Model", rooms: true, context: c }}))),
}};
doc.close();
return out;
"#,
            refused = json!(refused)
        );
        let out = eval_cad_script(&script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let r = &out["result"];
        for key in ["plain", "inline", "inside", "docInside"] {
            assert_eq!(r[key], json!(""), "{key} must succeed without reading outside files: {r}");
        }
        for key in ["module", "doc", "rooms"] {
            let errs = r[key].as_array().unwrap_or_else(|| panic!("{key}: {r}"));
            assert_eq!(errs.len(), refused.len(), "{r}");
            for (raw, e) in refused.iter().zip(errs) {
                let e = e.as_str().unwrap_or_default();
                assert!(e.contains("escapes workspace boundary"), "{key} {raw}: {e}");
            }
        }
    }
}
