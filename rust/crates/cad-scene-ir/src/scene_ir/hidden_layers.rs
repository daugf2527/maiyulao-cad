//! Structured tracking and opt-in inclusion of entities on frozen, turned-off,
//! or viewport-frozen layers (#288).
//!
//! Default read-only pipelines preserve AutoCAD visibility rules (`include_hidden_layers = false`)
//! so existing JSON outputs stay bit-for-bit identical (`json_parity`), while still counting
//! every skipped entity/ATTRIB by canonical layer name on [`NormalizedScene`].
//! In-process callers (such as `compiler_host`'s `cad.open(path)`) and `query --include-hidden`
//! can inspect [`HiddenLayerSummary`] or request a scene with `include_hidden_layers = true`.

use super::*;

/// Per-layer and total counts of entities/ATTRIBs skipped due to frozen, turned-off,
/// or viewport-frozen layers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HiddenLayerSummary {
    pub hidden_layer_entity_count: usize,
    pub hidden_by_layer: BTreeMap<String, usize>,
}

impl BuildCtx<'_> {
    pub(super) fn record_hidden_layer_skip(&mut self, layer: &str) {
        let raw = if layer.is_empty() { "0" } else { layer };
        let canon = self.layers.canonical_name(raw).to_string();
        self.hidden_layer_entity_count += 1;
        *self.hidden_by_layer.entry(canon).or_insert(0) += 1;
    }
}

impl NormalizedScene {
    /// Structured counts of entities/ATTRIBs hidden by frozen, turned-off, or viewport-frozen layers.
    pub fn hidden_layer_summary(&self) -> HiddenLayerSummary {
        HiddenLayerSummary {
            hidden_layer_entity_count: self.hidden_layer_entity_count,
            hidden_by_layer: self.hidden_by_layer.clone(),
        }
    }

    /// True when `layer` is turned off or frozen in the document's layer table.
    pub fn is_layer_hidden(&self, layer: &str) -> bool {
        self.layers.get(layer).is_some_and(|ls| !ls.visible)
    }

    /// True when `layer` is explicitly frozen in the document's layer table.
    pub fn is_layer_frozen(&self, layer: &str) -> bool {
        self.layers.get(layer).is_some_and(|ls| ls.frozen)
    }

    /// True when `layer` is turned off in the document's layer table.
    pub fn is_layer_off(&self, layer: &str) -> bool {
        self.layers.get(layer).is_some_and(|ls| ls.off)
    }

    /// Returns `(layer_hidden, layer_frozen)` tags for a serialized query row.
    /// Always `(false, false)` when the scene was built with default AutoCAD visibility
    /// (`include_hidden_layers == false`), guaranteeing 100% `json_parity` on default queries.
    pub(super) fn row_hidden_flags(&self, layer: &str) -> (bool, bool) {
        if !self.include_hidden_layers {
            return (false, false);
        }
        match self.layers.get(layer) {
            Some(ls) => (!ls.visible, ls.frozen),
            None => (false, false),
        }
    }
}

/// Load (or hit the LRU scene cache for) a [`NormalizedScene`] with explicit control over
/// whether frozen/turned-off/viewport-frozen layer entities are included (#288).
pub fn load_scene_with_hidden_layers(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    include_hidden_layers: bool,
) -> Result<Arc<NormalizedScene>, crate::CadError> {
    cache::load_snapshot_with_hidden(path_str, layout, auto_rotate, None, None, include_hidden_layers)
        .map_err(crate::CadError::from)
}

/// Load (or hit the LRU scene cache for) a [`NormalizedScene`] using an already-open
/// `CachedCadDoc` snapshot so large documents that bypass `CORE_DOC_CACHE` are not re-parsed
/// from disk (#288).
pub fn load_scene_snapshot_with_hidden(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
    snapshot: Option<(&Arc<crate::doc_loader::CachedCadDoc>, crate::cache_version::FileVersion)>,
    include_hidden_layers: bool,
) -> Result<Arc<NormalizedScene>, crate::CadError> {
    cache::load_snapshot_with_hidden(
        path_str,
        layout,
        auto_rotate,
        snapshot,
        None,
        include_hidden_layers,
    )
    .map_err(crate::CadError::from)
}

/// Build a [`NormalizedScene`] directly from an in-memory `CadDocument` with explicit control
/// over frozen/off/viewport-frozen layer inclusion (for in-process callers like `cad.open(path)`).
pub fn build_normalized_scene_with_hidden_layers(
    doc: &CadDocument,
    parent_path: Option<&Path>,
    layout_arg: &str,
    auto_rotate: bool,
    shx_dirs: &[PathBuf],
    include_hidden_layers: bool,
) -> Result<NormalizedScene, crate::CadError> {
    let xrefs = match parent_path {
        Some(p) if !p.as_os_str().is_empty() => crate::fidelity_ext::resolve_xrefs_rs(
            doc,
            p,
            crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
        ),
        _ => Vec::new(),
    };
    build_scene_with_diagnostics(
        doc,
        parent_path,
        crate::LayoutSelector::Selector(layout_arg),
        auto_rotate,
        shx_dirs,
        &xrefs,
        None,
        None,
        include_hidden_layers,
    )
    .map_err(crate::CadError::from)
}

/// Options for building an exact-raw-layout [`NormalizedScene`] with tracked XREF dependencies.
pub struct TrackedSceneOpts<'a> {
    pub host: &'a Path,
    pub raw_layout: &'a str,
    pub auto_rotate: bool,
    pub shx_dirs: &'a [PathBuf],
    pub policy: &'a crate::fidelity_ext::XrefSandboxPolicy,
}

/// Like [`build_normalized_scene_tracked`], but always resolves `opts.raw_layout` verbatim
/// without treating `""` or `"auto"` as auto-selection syntax.
pub fn build_normalized_scene_exact_tracked(
    doc: &CadDocument,
    opts: TrackedSceneOpts<'_>,
    deps: &mut crate::fidelity_ext::XrefDependencies,
) -> Result<NormalizedScene, crate::CadError> {
    let mut failures = crate::fidelity_ext::XrefFailures::default();
    let xrefs = if opts.host.as_os_str().is_empty() {
        Vec::new()
    } else {
        crate::fidelity_ext::resolve_xrefs_tracked(
            doc,
            opts.host,
            crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
            opts.policy,
            Some(deps),
            Some(&mut failures),
        )
    };
    build_scene_with_diagnostics(
        doc,
        Some(opts.host),
        crate::LayoutSelector::ExactRaw(opts.raw_layout),
        opts.auto_rotate,
        opts.shx_dirs,
        &xrefs,
        Some(&failures),
        None,
        false,
    )
    .map_err(crate::CadError::from)
}

/// Fast summary of entities/ATTRIBs hidden on frozen/off/viewport-frozen layers for a file+layout
/// (reuses the default cached `NormalizedScene` without triggering a second walk).
pub fn hidden_layer_summary_for_file(
    path_str: &str,
    layout: &str,
    auto_rotate: bool,
) -> Result<HiddenLayerSummary, crate::CadError> {
    let scene = load_or_build_scene_with_rotate(path_str, layout, auto_rotate)?;
    Ok(scene.hidden_layer_summary())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CadError, CadErrorCode};

    /// Every way to load `path` with this layout must report the same error.
    fn assert_errors(path: &Path, layout: &str, code: CadErrorCode, text: &str) {
        let path = path.to_str().unwrap();
        let errors: [Option<CadError>; 4] = [
            load_scene_with_hidden_layers(path, layout, false, false).err(),
            load_scene_with_hidden_layers(path, layout, false, true).err(),
            load_scene_snapshot_with_hidden(path, layout, false, None, true).err(),
            hidden_layer_summary_for_file(path, layout, false).err(),
        ];
        for error in errors {
            let error = error.expect("the drawing cannot be loaded");
            assert_eq!((error.code(), error.to_string().as_str()), (code, text));
        }
    }

    #[test]
    fn load_failures_keep_their_code_and_text() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.dxf");
        let text = format!("FileNotFound: {}", missing.display());
        assert_errors(&missing, "auto", CadErrorCode::FileNotFound, &text);

        // The layout name is echoed in the text and must not decide the code.
        let doc = CadDocument::new();
        let file = dir.path().join("plan.dxf");
        acadrust::DxfWriter::new(&doc).write_to_file(&file).unwrap();
        let text = "Layout 'FileNotFound' not found. Available: [\"Model\", \"Layout1\"]";
        assert_errors(&file, "FileNotFound", CadErrorCode::InvalidArgs, text);
        let error =
            build_normalized_scene_with_hidden_layers(&doc, None, "FileNotFound", false, &[], true)
                .err()
                .unwrap();
        assert_eq!(
            (error.code(), error.to_string().as_str()),
            (CadErrorCode::InvalidArgs, text)
        );
    }

    /// No reader returns such a document for an intact drawing.
    #[test]
    fn a_document_without_layouts_is_an_empty_drawing() {
        let mut doc = CadDocument::new();
        doc.objects.clear();
        doc.block_records.remove("*Model_Space");
        let error =
            build_normalized_scene_with_hidden_layers(&doc, None, "auto", false, &[], false)
                .err()
                .unwrap();
        assert_eq!(error.code(), CadErrorCode::EmptyDrawing);
        assert_eq!(
            error.to_string(),
            "EmptyFile: No layouts found in CAD document"
        );
    }
}
