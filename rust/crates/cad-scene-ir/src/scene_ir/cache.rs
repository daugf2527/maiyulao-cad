//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
use super::*;

/// Scene cache budget in bytes: `MAIYULAO_SCENE_CACHE_MB` / `CADPEEK_SCENE_CACHE_MB` (default 512).
pub fn scene_cache_budget_bytes() -> usize {
    cad_runtime::runtime_config::RuntimeConfig::from_env().scene_cache_bytes()
}

/// Whether a cached scene with XREF dependencies may be reused: `MAIYULAO_XREF_CACHE=0` / `CADPEEK_XREF_CACHE=0`
/// turns reuse off; unset or any other value keeps it on.
pub fn xref_scene_cache_enabled() -> bool {
    cad_runtime::runtime_config::RuntimeConfig::from_env().xref_cache_enabled
}

pub(super) fn storage<T>(items: &Vec<T>) -> usize {
    items.capacity().saturating_mul(std::mem::size_of::<T>())
}

pub(super) fn strings(items: &Vec<String>) -> usize {
    storage(items) + items.iter().map(String::capacity).sum::<usize>()
}

// Owned buffers use capacity. R-tree nodes and B-tree overhead are estimates.
pub(super) fn estimate_scene_bytes(scene: &NormalizedScene) -> usize {
    let mut spatial_bytes = spatial::SpatialBytes::default();
    // Rows, instance summaries and clip keys share paths. Count each allocation
    // once, even when nested INSERTs separate two uses of the same parent.
    let mut paths = rustc_hash::FxHashSet::default();
    let mut path_bytes = |path: &Arc<[String]>| {
        if path.is_empty() || !paths.insert(path.as_ptr()) { return 0; }
        2 * std::mem::size_of::<usize>() + std::mem::size_of_val(path.as_ref())
            + path.iter().map(String::capacity).sum::<usize>()
    };
    let mut attributes = rustc_hash::FxHashSet::default();
    let clip_bytes = scene.model_clips.iter().map(|(path, clip)| {
        std::mem::size_of::<(Arc<[String]>, ActiveClip)>()
            + path_bytes(path) + storage(&clip.ring.0)
            + std::mem::size_of::<geo::LineString<f64>>() + 2 * std::mem::size_of::<usize>()
    }).sum::<usize>();
    let mut bytes = clip_bytes + std::mem::size_of::<NormalizedScene>()
        + scene.path.capacity() + scene.active_layout.capacity()
        + scene.doc_id().map_or(0, str::len)
        + strings(&scene.doc_reasons) + strings(&scene.missing_xref_blocks)
        + [
            &scene.unresolved_blocks,
            &scene.view_inputs.missing,
            &scene.view_inputs.cycles,
            &scene.view_inputs.depth,
        ].iter().map(|refs| {
            strings(&refs.names) + refs.gate_layers.keys()
                .map(|gates| strings(gates) + 4 * std::mem::size_of::<usize>()).sum::<usize>()
        }).sum::<usize>()
        + storage(&scene.xref_issues) + scene.xref_issues.iter()
            .map(|i| i.block_name.capacity() + strings(&i.first_insert_handle_path)).sum::<usize>()
        + storage(&scene.entities) + storage(&scene.block_instances) + storage(&scene.viewport_rows)
        + storage(&scene.dim_samples) + strings(&scene.spline_errors) + strings(&scene.projection_errors)
        + strings(&scene.missing_shx_fonts)
        + (scene.entity_rtree.size() + scene.block_rtree.size()) * 96
        + scene.layers.states.capacity() * 64 + scene.layers.canonical_names.capacity() * 64;
    for e in &scene.entities {
        // Its entry in the text index, which may be built after this estimate.
        bytes += usize::from(e.text_center().is_some()) * 64;
        bytes += storage(&e.points) + storage(&e.seg_curvatures)
            + e.hatch_paths.as_deref().map_or(0, |paths|
                std::mem::size_of_val(paths) + std::mem::size_of_val(paths.ends.as_ref())
                + std::mem::size_of_val(paths.traits.as_ref())
                + paths.metric.as_ref().map_or(0, |m| std::mem::size_of_val(m.indices.as_ref())))
            + path_bytes(&e.block_path) + path_bytes(&e.insert_handle_path)
            + e.handle_hex.capacity() + e.etype.capacity() + e.layer.capacity() + e.space.capacity()
            + e.text.as_ref().map_or(0, String::capacity) + e.sub_id.as_ref().map_or(0, String::capacity)
            + e.contributors.as_deref().map_or(0, |parts| {
                std::mem::size_of_val(parts) + storage(parts)
                    + parts.iter().map(|p| p.handle_hex.capacity() + p.etype.capacity()
                        + p.sub_id.as_ref().map_or(0, String::capacity)).sum::<usize>()
            })
            + e.projected_arc.as_deref().map_or(0, std::mem::size_of_val)
            + e.pdf_origin.as_deref().map_or(0, std::mem::size_of_val)
            + e.spatial.as_ref().map_or(0, |s| s.bytes(&mut spatial_bytes))
            + e.spline_map.as_deref().map_or(0, |m| std::mem::size_of_val(m) + m.heap_bytes())
            + e.curve_segments.as_deref().map_or(0, |v| {
                std::mem::size_of::<Vec<PolyCurveSeg>>()
                    + v.capacity() * std::mem::size_of::<PolyCurveSeg>()
            });
    }
    let mut insert_fields = rustc_hash::FxHashSet::default();
    for b in &scene.block_instances {
        if Arc::strong_count(&b.definition) == 1 || insert_fields.insert(Arc::as_ptr(&b.definition)) {
            bytes += std::mem::size_of::<InsertFields>() + 2 * std::mem::size_of::<usize>()
                + b.handle_hex.capacity() + b.block_name.capacity() + b.raw_block_name.capacity()
                + b.canonical_block.as_ref().map_or(0, String::capacity)
                + b.layer.capacity() + b.space.capacity()
                + std::mem::size_of_val(b.attrib_entries.as_ref())
                + b.attrib_entries.iter()
                    .map(|e| e.tag.capacity() + e.value.capacity() + e.handle_hex.capacity())
                    .sum::<usize>();
        }
        bytes += path_bytes(&b.insert_handle_path)
            + if attributes.insert(Arc::as_ptr(&b.attribs)) {
                2 * std::mem::size_of::<usize>() + std::mem::size_of_val(b.attribs.as_ref())
                    + b.attribs.iter().map(|(k,v)| k.capacity() + v.capacity() + 80).sum::<usize>()
            } else { 0 };
    }
    bytes
}

pub(super) use crate::cache_version::{FileVersion, KeyLocks, MAX_LOAD_ATTEMPTS};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SceneKey {
    pub(super) path: String,
    pub(super) layout: String,
    pub(super) exact_layout: bool,
    pub(super) auto_rotate: bool,
    pub(super) policy: crate::fidelity_ext::XrefSandboxPolicy,
    pub(super) include_hidden_layers: bool,
}

pub(super) struct CachedSceneSlot {
    pub(super) key: SceneKey,
    pub(super) version: FileVersion,
    pub(super) dependencies: Arc<crate::fidelity_ext::XrefDependencies>,
    pub(super) est_bytes: usize,
    pub(super) scene: Arc<NormalizedScene>,
    /// Non-owning handle to the `CadDocument` that built `scene`, allowing lazy
    /// `query_enrich` materialization with zero extra disk hashing and zero retention
    /// after `CORE_DOC_CACHE` eviction or request completion.
    pub(super) source_doc: std::sync::Weak<acadrust::CadDocument>,
}

struct WeakSceneSlot {
    key: SceneKey,
    version: FileVersion,
    dependencies: Arc<crate::fidelity_ext::XrefDependencies>,
    weak: std::sync::Weak<NormalizedScene>,
    source_doc: std::sync::Weak<acadrust::CadDocument>,
}

#[derive(Default)]
pub(super) struct SceneLruCache {
    strong: crate::cache_version::BudgetCache<CachedSceneSlot>,
    live: Vec<WeakSceneSlot>,
}

impl std::ops::Deref for SceneLruCache {
    type Target = crate::cache_version::BudgetCache<CachedSceneSlot>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.strong
    }
}

impl std::ops::DerefMut for SceneLruCache {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.strong
    }
}

impl crate::cache_version::CacheEntry for CachedSceneSlot {
    fn conflicts(&self, other: &Self) -> bool {
        self.key == other.key
    }

    fn estimated_bytes(&self) -> usize {
        self.est_bytes
    }
}

impl SceneLruCache {
    pub(super) fn new() -> Self {
        Self {
            strong: crate::cache_version::BudgetCache::new(),
            live: Vec::new(),
        }
    }

    fn prune_live(&mut self) {
        self.live.retain(|s| s.weak.strong_count() > 0);
    }

    fn hint_for_key(&mut self, key: &SceneKey) -> Option<(FileVersion, Arc<crate::fidelity_ext::XrefDependencies>)> {
        if let Some(h) = self
            .strong
            .entries
            .iter()
            .find(|s| &s.key == key)
            .map(|s| (s.version, Arc::clone(&s.dependencies)))
        {
            return Some(h);
        }
        self.prune_live();
        self.live
            .iter()
            .rev()
            .find(|s| &s.key == key)
            .map(|s| (s.version, Arc::clone(&s.dependencies)))
    }

    fn hint_for_path(
        &mut self,
        path: &str,
        policy: &crate::fidelity_ext::XrefSandboxPolicy,
    ) -> Option<(FileVersion, Arc<crate::fidelity_ext::XrefDependencies>)> {
        if let Some(h) = self
            .strong
            .entries
            .iter()
            .rev()
            .find(|s| &s.key.policy == policy && s.key.path == path)
            .map(|s| (s.version, Arc::clone(&s.dependencies)))
        {
            return Some(h);
        }
        self.prune_live();
        self.live
            .iter()
            .rev()
            .find(|s| &s.key.policy == policy && s.key.path == path)
            .map(|s| (s.version, Arc::clone(&s.dependencies)))
    }

    fn find_scene_and_doc(&mut self, matches: impl Fn(&SceneKey) -> bool) -> Option<(Arc<NormalizedScene>, std::sync::Weak<acadrust::CadDocument>)> {
        if let Some(s) = self.strong.entries.iter().find(|s| matches(&s.key)) {
            return Some((Arc::clone(&s.scene), s.source_doc.clone()));
        }
        self.prune_live();
        self.live.iter().rev().find_map(|s| {
            if !matches(&s.key) {
                return None;
            }
            let scene = s.weak.upgrade()?;
            Some((scene, s.source_doc.clone()))
        })
    }

    fn record_live(&mut self, slot: &CachedSceneSlot) {
        self.prune_live();
        self.live.retain(|s| s.key != slot.key);
        self.live.push(WeakSceneSlot {
            key: slot.key.clone(),
            version: slot.version,
            dependencies: Arc::clone(&slot.dependencies),
            weak: Arc::downgrade(&slot.scene),
            source_doc: slot.source_doc.clone(),
        });
    }

    fn insert_slot(&mut self, slot: CachedSceneSlot, budget: usize) -> Vec<CachedSceneSlot> {
        if budget > 0 {
            self.record_live(&slot);
        } else {
            self.live.clear();
        }
        self.strong.insert_with_budget(slot, budget)
    }

    pub(super) fn charge(&mut self, scene: &NormalizedScene, bytes: usize, budget: usize) -> Option<CachedSceneSlot> {
        let index = self.strong.entries.iter().position(|s| std::ptr::eq(s.scene.as_ref(), scene))?;
        let slot = &mut self.strong.entries[index];
        slot.est_bytes = slot.est_bytes.saturating_add(bytes);
        if self.total_bytes() > budget {
            return Some(self.strong.entries.remove(index));
        }
        None
    }

    pub(super) fn get_matching(&mut self, key: &SceneKey, version: FileVersion) -> Option<Arc<NormalizedScene>> {
        if let Some(slot) = self.strong.promote(|s| &s.key == key && s.version.same_content(version)) {
            slot.version = version;
            return Some(Arc::clone(&slot.scene));
        }
        self.prune_live();
        let slot = self.live.iter_mut().rev().find(|s| &s.key == key && s.version.same_content(version))?;
        let hit = slot.weak.upgrade()?;
        slot.version = version;
        Some(hit)
    }
}

pub(super) static SCENE_CACHE: OnceLock<Mutex<SceneLruCache>> = OnceLock::new();
pub(super) static SCENE_INFLIGHT_LOCKS: KeyLocks = KeyLocks::new();

pub(super) fn lock_scene_cache(m: &Mutex<SceneLruCache>) -> std::sync::MutexGuard<'_, SceneLruCache> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn scene_cache() -> &'static Mutex<SceneLruCache> {
    SCENE_CACHE.get_or_init(|| {
        cad_runtime::memory_budget::register_cache_eviction_hook(evict_idle_scene_cache);
        Mutex::new(SceneLruCache::new())
    })
}

fn trim_evicted_scenes(evicted: Vec<CachedSceneSlot>) {
    let large_evicted = evicted
        .iter()
        .any(|s| s.est_bytes >= SCENE_TRIM_EVICT_THRESHOLD_BYTES);
    drop(evicted);
    if large_evicted {
        crate::maybe_trim_heap(60_000);
    }
}

/// Pressure-triggered eviction: drop idle strong cache entries while preserving live `Weak`
/// scene handles for concurrent in-flight consumers.
pub fn evict_idle_scene_cache() {
    super::paperspace_measure::clear_ps_breakdown_cache();
    let evicted: Vec<CachedSceneSlot> = SCENE_CACHE
        .get()
        .map(|m| {
            let mut lru = lock_scene_cache(m);
            lru.prune_live();
            lru.strong.evict_idle()
        })
        .unwrap_or_default();
    trim_evicted_scenes(evicted);
}

pub fn clear_scene_cache() {
    super::paperspace_measure::clear_ps_breakdown_cache();
    let evicted: Vec<CachedSceneSlot> = SCENE_CACHE
        .get()
        .map(|m| {
            let mut lru = lock_scene_cache(m);
            lru.live.clear();
            lru.strong.clear()
        })
        .unwrap_or_default();
    trim_evicted_scenes(evicted);
}

/// Load a scene from a stable snapshot. The per-key guard never holds the global LRU mutex.
pub fn load_or_build_scene_with_rotate(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
) -> Result<Arc<NormalizedScene>, String> {
    load_scene_snapshot(path_str, layout, auto_rotate, None)
}

/// Load a scene by exact raw DXF layout name (never treating `"auto"` or `""` as selector syntax).
pub fn load_or_build_scene_exact_with_rotate(
    path_str: &str,
    raw_layout: &str,
    auto_rotate: bool,
) -> Result<Arc<NormalizedScene>, crate::CadError> {
    load_snapshot_with_selector(
        path_str,
        crate::LayoutSelector::ExactRaw(raw_layout),
        auto_rotate,
        None,
        false,
    )
}

// XREF search starts in the directory used to open the drawing. Resolve that
// directory once, without following a symlink at the drawing's own filename.
pub fn scene_host_path(path: &Path) -> PathBuf {
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        // Path::file_name strips trailing separators and "/." even on files.
        if !path.as_os_str().as_encoded_bytes().ends_with(name.as_encoded_bytes()) {
            return path.to_owned();
        }
        let dir = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        if let Ok(root) = std::fs::canonicalize(dir) {
            if root.to_str().is_some() {
                return root.join(name);
            }
        }
    }
    path.to_owned()
}

pub fn load_scene_snapshot(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    snapshot: Option<(&Arc<crate::doc_loader::CachedCadDoc>, FileVersion)>,
) -> Result<Arc<NormalizedScene>, String> {
    load_snapshot(path_str, layout, auto_rotate, snapshot, None)
}

pub(super) struct QueryWindow {
    pub(super) instances: bool,
    pub(super) bounds: Option<[f64; 4]>,
    pub(super) page: Option<array_page::Request>,
    pub(super) total: std::cell::Cell<Option<usize>>,
    pub(super) pruned: std::cell::Cell<bool>,
}

fn record_scene_build_flow(scene: &NormalizedScene, layout: &str, hid: bool, kind: &str) {
    crate::cad_flow_step!(
        "scene.build",
        format!("{layout},hid={}", usize::from(hid)),
        format!("{kind},layout={},prims={},hid_skip={}", scene.active_layout, scene.entities.len(), scene.hidden_layer_entity_count)
    );
}

pub(super) fn load_snapshot(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    snapshot: Option<(&Arc<crate::doc_loader::CachedCadDoc>, FileVersion)>,
    window: Option<&QueryWindow>,
) -> Result<Arc<NormalizedScene>, String> {
    load_snapshot_with_hidden(path_str, layout, auto_rotate, snapshot, window, false)
}

fn append_document_diagnostics(scene: &mut NormalizedScene, probe: &crate::ProbeInfo) {
    let blocked = scene.xref_issues.iter().filter(|i| matches!(
        i.reason, "sandbox_traversal" | "sandbox_absolute" | "disabled"
    )).count();
    let model = scene.is_model_space;
    let probe = probe.for_layout(&scene.active_layout);
    if !model && !probe.pdf_layout_scales.is_empty() {
        // The root XRecord in a whole PDF describes page one, even on an NTS sheet.
        scene.pdf_scale_provenance = probe.pdf_scale_ratio.map(|_| calibrated_pdf_mm());
        scene.calibrated_scale = scene.pdf_scale_provenance.clone();
    }
    crate::append_scene_doc_degraded_reasons(&mut scene.doc_reasons, &probe, blocked, model);
}

pub(super) fn load_snapshot_with_hidden(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    snapshot: Option<(&Arc<crate::doc_loader::CachedCadDoc>, FileVersion)>,
    window: Option<&QueryWindow>,
    include_hidden_layers: bool,
) -> Result<Arc<NormalizedScene>, String> {
    load_snapshot_core(LoadSnapshotOpts {
        path_str,
        selector: crate::LayoutSelector::Selector(layout),
        auto_rotate,
        snapshot,
        window,
        include_hidden_layers,
    })
    .map_err(String::from)
}

pub(super) fn load_snapshot_with_selector(
    path_str: &str,
    selector: crate::LayoutSelector<'_>,
    auto_rotate: bool,
    window: Option<&QueryWindow>,
    include_hidden_layers: bool,
) -> Result<Arc<NormalizedScene>, crate::CadError> {
    load_snapshot_core(LoadSnapshotOpts {
        path_str,
        selector,
        auto_rotate,
        snapshot: None,
        window,
        include_hidden_layers,
    })
}

struct LoadSnapshotOpts<'a> {
    path_str: &'a str,
    selector: crate::LayoutSelector<'a>,
    auto_rotate: bool,
    snapshot: Option<(&'a Arc<crate::doc_loader::CachedCadDoc>, FileVersion)>,
    window: Option<&'a QueryWindow>,
    include_hidden_layers: bool,
}

fn build_scene_key(
    path: &Path,
    selector: crate::LayoutSelector<'_>,
    auto_rotate: bool,
    include_hidden_layers: bool,
) -> SceneKey {
    let layout = selector.as_layout_arg();
    let exact_layout = selector.is_exact();
    SceneKey {
        path: path.to_string_lossy().into_owned(),
        layout: if !exact_layout && layout.trim().is_empty() {
            "auto"
        } else {
            layout
        }
        .to_owned(),
        exact_layout,
        auto_rotate,
        policy: crate::fidelity_ext::current_xref_sandbox_policy(path),
        include_hidden_layers,
    }
}

fn can_record_request_scene(layout: &str, exact_layout: bool) -> bool {
    !(exact_layout && (layout.trim().is_empty() || layout.eq_ignore_ascii_case("auto")))
}

fn load_snapshot_core(opts: LoadSnapshotOpts<'_>) -> Result<Arc<NormalizedScene>, crate::CadError> {
    let LoadSnapshotOpts {
        path_str,
        selector,
        auto_rotate,
        snapshot,
        window,
        include_hidden_layers,
    } = opts;
    let layout = selector.as_layout_arg();
    let exact_layout = selector.is_exact();
    let host = scene_host_path(Path::new(path_str));
    let path = host.as_path();
    let key = build_scene_key(path, selector, auto_rotate, include_hidden_layers);
    let budget = scene_cache_budget_bytes();
    let cache = scene_cache();
    let generation = lock_scene_cache(cache).generation;
    let key_lock = SCENE_INFLIGHT_LOCKS.acquire(&format!("{key:?}"));
    let _guard = crate::cache_version::wait_for_key(&key_lock)?;
    for _ in 0..MAX_LOAD_ATTEMPTS {
        crate::cache_version::check_cancelled()?;
        if let Some(w) = window {
            w.total.set(None);
            w.pruned.set(false);
        }
        let allow_xref_cache = xref_scene_cache_enabled();
        let previous = lock_scene_cache(cache).hint_for_key(&key);
        let mut known = None;
        if let Some((old, deps)) = previous {
            let version = FileVersion::read(path, Some(old))?;
            if snapshot.is_some_and(|(_, expected)| !expected.same_content(version)) {
                return Err("InputChanged: drawing changed after layout selection".into());
            }
            if budget != 0 && (allow_xref_cache || deps.is_empty())
                && old.same_content(version) && deps.is_current(&key.policy)
                && (deps.is_empty() || version.unchanged(path))
            {
                // Only this key's builder can insert. A concurrent clear/eviction
                // removes the slot, in which case we fall through to a fresh load.
                let hit = lock_scene_cache(cache).get_matching(&key, version);
                if let Some(hit) = hit {
                    // A request answers with one identity: compare against the one it
                    // already recorded, or derive it once from the cached dependencies.
                    if let Some((doc_id, _)) = crate::doc_loader::request_identity(path_str) {
                        if hit.doc_id() != Some(doc_id.as_str()) {
                            return Err("InputChanged: drawing changed during request".into());
                        }
                    } else {
                        crate::doc_loader::derive_request_identity(path_str, version, &deps, &key.policy, path)?;
                    }
                    if window.is_none()
                        && !include_hidden_layers
                        && can_record_request_scene(layout, exact_layout)
                    {
                        crate::doc_loader::record_request_scene(path_str, layout, auto_rotate, &hit);
                    }
                    record_scene_build_flow(&hit, layout, include_hidden_layers, "hit");
                    return Ok(hit);
                }
            }
            known = Some(version);
        }
        let (cached, version) = if let Some((doc, version)) = snapshot {
            if !version.unchanged(path) {
                return Err("InputChanged: drawing changed after layout selection".into());
            }
            (Arc::clone(doc), version)
        } else {
            let (doc, _, version) =
                crate::doc_loader::load_versioned_doc_for_layout(path_str, layout, known)?;
            (doc, version)
        };
        let mut deps = crate::fidelity_ext::XrefDependencies::default();
        let mut failures = crate::fidelity_ext::XrefFailures::default();
        let xrefs = crate::fidelity_ext::resolve_xrefs_tracked(
            &cached.doc, path, crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH, &key.policy,
            Some(&mut deps), Some(&mut failures),
        );
        let build_selector = if key.exact_layout {
            crate::LayoutSelector::ExactRaw(&key.layout)
        } else {
            crate::LayoutSelector::Selector(&key.layout)
        };
        let mut scene = build_scene_with_diagnostics(
            &cached.doc, Some(path), build_selector, auto_rotate, &[], &xrefs,
            Some(&failures), window.filter(|_| known.is_none()), include_hidden_layers,
        )?;
        drop(failures);
        drop(xrefs);
        // A large drawing may have bypassed the document cache. Capture the
        // diagnostics from this snapshot before releasing its only owner.
        append_document_diagnostics(&mut scene, &cached.probe);
        // Lazily initialize query_enrich on first actual query enrichment request so
        // `query --count-only`, `measure`, `audit`, and `loops` never pay upfront full-doc scans.
        scene.query_enrich = Some(Arc::new(OnceLock::new()));
        let source_doc = Arc::downgrade(&cached.doc);
        drop(cached);
        crate::cache_version::check_cancelled()?;
        // The scene comes from the in-memory document whose host version was re-checked
        // after parsing, so hashing the host again cannot change which content the scene
        // and its doc_id describe. Later host edits are caught by the hit-path checks.
        if !deps.is_current(&key.policy) {
            continue;
        }
        scene.path = key.path.clone();
        let (doc_id, legacy) = deps.identity(version, &key.policy, path);
        scene.doc_id = Some(doc_id.as_str().into());
        let est_bytes = estimate_scene_bytes(&scene).saturating_add(deps.estimated_bytes());
        scene._mem_lease = crate::memory_budget::reserve_shared("cached scene", est_bytes)?;
        let cacheable = !deps.incomplete && (allow_xref_cache || deps.is_empty())
            && !window.is_some_and(|w| w.pruned.get());
        let dependencies = Arc::new(deps);
        let scene = Arc::new(scene);
        crate::cache_version::check_cancelled()?;
        let evicted = {
            let slot = CachedSceneSlot {
                key, version, dependencies, est_bytes, scene: Arc::clone(&scene), source_doc,
            };
            let mut lru = lock_scene_cache(cache);
            if !cacheable {
                Vec::new()
            } else if generation != lru.generation {
                // An explicit `clear_scene_cache()` ran while building: never resurrect into `live`.
                Vec::new()
            } else {
                lru.insert_slot(slot, budget)
            }
        };
        drop(_guard);
        let large = evicted.iter().any(|s| s.est_bytes >= SCENE_TRIM_EVICT_THRESHOLD_BYTES);
        drop(evicted);
        crate::maybe_trim_heap(if large { 60_000 } else { scene.entities.len() });
        crate::doc_loader::record_request_identity(path_str, &doc_id, legacy.as_deref())?;
        if window.is_none()
            && !include_hidden_layers
            && can_record_request_scene(layout, exact_layout)
        {
            crate::doc_loader::record_request_scene(path_str, layout, auto_rotate, &scene);
        }
        record_scene_build_flow(&scene, layout, include_hidden_layers, "built");
        return Ok(scene);
    }
    Err(crate::CadError::from(
        "InputChanged: file changed repeatedly during scene construction",
    ))
}

/// Load (or hit [`SCENE_CACHE`]) with `auto_rotate = true`.
pub fn load_or_build_scene(path_str: &str, layout: &str) -> Result<Arc<NormalizedScene>, String> {
    load_or_build_scene_with_rotate(path_str, layout, true)
}

/// Non-building typed lookup of the cached query-enrichment payload from [`SCENE_CACHE`].
/// Returns `None` until [`get_or_init_cached_query_enrich_any`] (or `_for_file_any`) has
/// lazily materialized it for this cached scene slot.
pub fn peek_cached_query_enrich_any<T: Send + Sync + 'static>(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
) -> Option<Arc<T>> {
    let host = scene_host_path(Path::new(path_str));
    let path = host.as_path();
    let key = SceneKey {
        path: path.to_string_lossy().into_owned(),
        layout: if layout.trim().is_empty() { "auto" } else { layout }.to_owned(),
        exact_layout: false,
        auto_rotate,
        policy: crate::fidelity_ext::current_xref_sandbox_policy(path),
        include_hidden_layers: false,
    };
    let cache = SCENE_CACHE.get()?;
    let mut lru = lock_scene_cache(cache);
    lru.find_scene_and_doc(|k| k == &key)
        .and_then(|(s, _)| s.query_enrich_any::<T>())
}

/// Non-building typed lookup matching any cached scene slot for `path_str` (used by CLI query
/// finalization and cache-laziness verification).
pub fn peek_cached_query_enrich_for_file_any<T: Send + Sync + 'static>(
    path_str: &str,
) -> Option<Arc<T>> {
    let host = scene_host_path(Path::new(path_str));
    let target = host.to_string_lossy();
    let cache = SCENE_CACHE.get()?;
    let mut lru = lock_scene_cache(cache);
    lru.find_scene_and_doc(|k| k.path == target)
        .and_then(|(s, _)| s.query_enrich_any::<T>())
}

fn materialize_query_enrich_any<T: Send + Sync + 'static>(
    path_str: &str,
    cell: &OnceLock<Arc<dyn std::any::Any + Send + Sync>>,
    scene: &NormalizedScene,
    source_doc: &std::sync::Weak<acadrust::CadDocument>,
    build: impl FnOnce(&acadrust::CadDocument, &NormalizedScene, Option<&Path>) -> T,
) -> Option<Arc<T>> {
    if let Some(existing) = cell.get() {
        if let Ok(typed) = Arc::downcast::<T>(Arc::clone(existing)) {
            return Some(typed);
        }
    }
    let doc: Arc<acadrust::CadDocument> = source_doc
        .upgrade()
        .or_else(|| crate::doc_loader::request_loaded_doc(path_str).map(|c| Arc::clone(&c.doc)))
        .or_else(|| {
            crate::doc_loader::load_cad_doc_cached(path_str)
                .ok()
                .map(|c| Arc::clone(&c.doc))
        })?;
    let computed: Arc<dyn std::any::Any + Send + Sync> =
        Arc::new(build(&doc, scene, Some(Path::new(path_str))));
    let stored = cell.get_or_init(|| computed);
    Arc::downcast::<T>(Arc::clone(stored)).ok()
}

/// Lazily compute and memoize a type-erased query enrichment payload on a matching
/// [`SCENE_CACHE`] slot so paginated `cad_query` requests pay at most once per scene and
/// never block non-enriching scene builders (`query --count-only`, `measure`, `audit`, `loops`).
pub fn get_or_init_cached_query_enrich_any<T: Send + Sync + 'static>(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    build: impl FnOnce(&acadrust::CadDocument, &NormalizedScene, Option<&Path>) -> T,
) -> Option<Arc<T>> {
    let host = scene_host_path(Path::new(path_str));
    let path = host.as_path();
    let key = SceneKey {
        path: path.to_string_lossy().into_owned(),
        layout: if layout.trim().is_empty() { "auto" } else { layout }.to_owned(),
        exact_layout: false,
        auto_rotate,
        policy: crate::fidelity_ext::current_xref_sandbox_policy(path),
        include_hidden_layers: false,
    };
    let (cell, scene, source_doc) = {
        let cache = SCENE_CACHE.get()?;
        let mut lru = lock_scene_cache(cache);
        let (scene, source_doc) = lru.find_scene_and_doc(|k| k == &key)?;
        (scene.query_enrich_cell_any()?, scene, source_doc)
    };
    materialize_query_enrich_any(path_str, &cell, &scene, &source_doc, build)
}

/// Lazily compute and memoize a type-erased query enrichment payload on any matching
/// [`SCENE_CACHE`] slot for `path_str` (used by CLI query finalization when layout/rotation
/// was resolved upstream).
pub fn get_or_init_cached_query_enrich_for_file_any<T: Send + Sync + 'static>(
    path_str: &str,
    build: impl FnOnce(&acadrust::CadDocument, &NormalizedScene, Option<&Path>) -> T,
) -> Option<Arc<T>> {
    let host = scene_host_path(Path::new(path_str));
    let target = host.to_string_lossy();
    let (cell, scene, source_doc) = {
        let cache = SCENE_CACHE.get()?;
        let mut lru = lock_scene_cache(cache);
        let (scene, source_doc) = lru.find_scene_and_doc(|k| k.path == target)?;
        (scene.query_enrich_cell_any()?, scene, source_doc)
    };
    materialize_query_enrich_any(path_str, &cell, &scene, &source_doc, build)
}

/// Compute the document identity `(doc_id, legacy_v1)` for `path` covering the host drawing,
/// all recursively resolved XREF file contents, unresolved/missing XREF entries, and the
/// active XREF sandbox policy. Reuses validated [`SCENE_CACHE`] dependency metadata on the
/// hot path so cursor pagination detects edits to either the host file or any attached XREF
/// without duplicating dependency resolution logic. Inside a request the identity already
/// recorded for the caller's path string wins.
pub fn drawing_identity(path: &Path) -> Result<(String, Option<String>), String> {
    // The request-scoped document loader matches the caller's original path.
    let requested = path.to_string_lossy();
    let host = scene_host_path(path);
    let path = host.as_path();
    let policy = crate::fidelity_ext::current_xref_sandbox_policy(path);
    let path_str = path.to_string_lossy();

    let cache = scene_cache();
    let cached_hint = lock_scene_cache(cache).hint_for_path(path_str.as_ref(), &policy);

    let mut known = None;
    if let Some((old, deps)) = cached_hint {
        let version = FileVersion::read(path, Some(old))?;
        if old.same_content(version)
            && deps.is_current(&policy)
            && (deps.is_empty() || version.unchanged(path))
        {
            return crate::doc_loader::derive_request_identity(&requested, version, &deps, &policy, path);
        }
        known = Some(version);
    }

    crate::cad_trace::count_identity(crate::cad_trace::IdentityCounter::IdentityColdPaths, 1);
    for _ in 0..MAX_LOAD_ATTEMPTS {
        crate::cache_version::check_cancelled()?;
        let (cached, _, version) = crate::doc_loader::load_versioned_doc(&requested, known)?;
        let mut deps = crate::fidelity_ext::XrefDependencies::default();
        let _xrefs = crate::fidelity_ext::resolve_xrefs_tracked(
            &cached.doc,
            path,
            crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
            &policy,
            Some(&mut deps),
            None,
        );
        drop(_xrefs);
        drop(cached);
        crate::cache_version::check_cancelled()?;
        if deps.is_current(&policy) && version.unchanged(path) {
            return crate::doc_loader::derive_request_identity(&requested, version, &deps, &policy, path);
        }
        known = Some(FileVersion::read(path, Some(version))?);
    }
    Err("InputChanged: drawing or attached XREFs changed repeatedly while computing snapshot version".to_owned())
}

/// The `doc_id` alone, as reported under `snapshot_version`.
pub fn drawing_snapshot_version(path: &Path) -> Result<String, String> {
    drawing_identity(path).map(|(id, _)| id)
}

#[cfg(test)]
mod weak_cache_tests {
    use super::*;

    #[test]
    fn scene_lru_cache_shares_live_weak_handle_when_entry_exceeds_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oversized_scene.dxf");
        std::fs::write(&path, b"0\nEOF\n").unwrap();
        let version = FileVersion::read(&path, None).unwrap();
        let key = SceneKey {
            path: path.to_string_lossy().into_owned(),
            layout: "Model".to_owned(),
            exact_layout: false,
            auto_rotate: true,
            policy: crate::fidelity_ext::current_xref_sandbox_policy(&path),
            include_hidden_layers: false,
        };
        let scene = Arc::new(
            build_normalized_scene_with_opts(&acadrust::CadDocument::new(), None, "Model", false, &[])
                .unwrap(),
        );
        let deps = Arc::new(crate::fidelity_ext::XrefDependencies::default());
        let mut lru = SceneLruCache::new();
        let evicted = lru.insert_slot(
            CachedSceneSlot {
                key: key.clone(),
                version,
                dependencies: Arc::clone(&deps),
                est_bytes: 2048,
                scene: Arc::clone(&scene),
                source_doc: std::sync::Weak::new(),
            },
            128,
        );
        assert_eq!(evicted.len(), 1);
        drop(evicted);
        assert!(lru.entries.is_empty(), "oversized scene must bypass strong cache");
        assert!(lru.hint_for_key(&key).is_some());
        assert!(lru.hint_for_path(&key.path, &key.policy).is_some());

        // Pressure eviction clears strong entries while keeping live Weak handle intact.
        lru.prune_live();
        let _ = lru.strong.clear();
        let hit = lru.get_matching(&key, version).expect("live Weak scene must upgrade");
        assert!(Arc::ptr_eq(&hit, &scene));

        drop(hit);
        drop(scene);
        assert!(lru.hint_for_key(&key).is_none());
        assert!(lru.live.is_empty());
    }

    #[test]
    fn exact_raw_auto_layout_does_not_collide_with_selector_auto_in_scene_cache() {
        use acadrust::{entities::Line, CadDocument, DxfWriter, EntityType};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auto_tab.dxf");
        let mut doc = CadDocument::new();
        doc.header.show_model_space = true;
        doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0)))
            .unwrap();
        doc.add_layout("auto").unwrap();
        let paper_line = Line::from_coords(100.0, 0.0, 0.0, 120.0, 0.0, 0.0);
        doc.add_entity_to_layout(EntityType::Line(paper_line), "auto")
            .unwrap();
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        let p = path.to_str().unwrap();

        let (sel_first, exact_after, cached_after) = crate::doc_loader::with_request_snapshot(p, || {
            let sel = load_or_build_scene_with_rotate(p, "auto", false).unwrap();
            let exact = load_or_build_scene_exact_with_rotate(p, "auto", false).unwrap();
            let cached = crate::doc_loader::request_cached_scene(p, "auto", false).unwrap();
            (sel, exact, cached)
        });
        assert!(sel_first.active_layout.eq_ignore_ascii_case("Model"));
        assert_eq!(exact_after.active_layout, "auto");
        assert!(cached_after.active_layout.eq_ignore_ascii_case("Model"));
        assert!(!Arc::ptr_eq(&sel_first, &exact_after));

        // Reverse order: exact `"auto"` cached first must not poison selector `"auto"`.
        clear_scene_cache();
        let (exact_first, cached_before_sel, sel_after) =
            crate::doc_loader::with_request_snapshot(p, || {
                let exact = load_or_build_scene_exact_with_rotate(p, "auto", false).unwrap();
                let before = crate::doc_loader::request_cached_scene(p, "auto", false);
                let sel = load_or_build_scene_with_rotate(p, "auto", false).unwrap();
                (exact, before, sel)
            });
        assert_eq!(exact_first.active_layout, "auto");
        assert!(cached_before_sel.is_none());
        assert!(sel_after.active_layout.eq_ignore_ascii_case("Model"));
        assert!(!Arc::ptr_eq(&exact_first, &sel_after));
    }
}

