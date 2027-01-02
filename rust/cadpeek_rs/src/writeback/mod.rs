//! Unified staging, preflight, fidelity validation, and atomic publication gate for all
//! native CAD writers (`health_annotate`, `drawing::create`, `drawing::edit`, `batch_frames`).
mod annotation_labels;
mod annotation_storage;
pub(crate) use annotation_labels::{context_blocks, single_scale_label, verify_contexts};
mod conservation;
mod default_styles;
mod dwg;
#[cfg(test)]
mod dwg_tests;
mod fidelity;
pub(crate) mod inventory;
mod preflight;
pub(crate) mod r12;
mod r12_handles;
pub(crate) mod references;
pub mod spec_audit;
mod spline_net;
mod table_fields;
mod table_roundtrip;

pub(crate) use conservation::{
    close, mtext_is_annotative, near, normalize_table_roundtrip_common, same_attributes,
    same_block_identity, same_common, same_entity_geometry, same_owned, same_review,
    same_spline_shape, same_viewport_projection,
};
pub(crate) use spline_net::dxf_spline_from_fit;
pub(crate) use fidelity::{
    verify_doc_settings, writeback_differences, writeback_fidelity_report,
};
pub(crate) use preflight::{
    check_encoding, prepare_document_for_write, purge_dangling_handles, PreflightOptions,
    PreflightOutcome,
};
pub(crate) use spec_audit::is_non_default_transparency;
pub use preflight::sanitize_doc_for_dwg_write;
pub(crate) use references::{
    check_references, check_references_typed, remove_draw_order_entries,
};

pub(crate) fn same_geometry_payload(
    a: &acadrust::EntityType,
    b: &acadrust::EntityType,
) -> bool {
    conservation::same_payload(a, b)
}

use acadrust::{CadDocument, DwgWriter, DxfWriter};
use std::{fs, path::Path};

/// Per-target publication locks keyed by canonicalized parent + file name so concurrent
/// writers targeting the same output path serialize cleanly without corrupting targets or
/// racing on permissions/replace.
static WRITEBACK_LOCKS: crate::cache_version::KeyLocks = crate::cache_version::KeyLocks::new();

fn normalized_target_lock_key(target: &Path) -> String {
    let mut cur = target;
    let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
    while let Some(name) = cur.file_name() {
        let parent = cur.parent().unwrap_or(Path::new(""));
        let parent_dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(mut base) = parent_dir.canonicalize() {
            base.push(name);
            for seg in tail.iter().rev() {
                base.push(seg);
            }
            return base.to_string_lossy().into_owned();
        }
        tail.push(name);
        if parent.as_os_str().is_empty() {
            break;
        }
        cur = parent;
    }
    target
        .canonicalize()
        .unwrap_or_else(|_| target.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn same_target_path(input: &Path, output: &Path) -> bool {
    if input == output {
        return true;
    }
    #[cfg(unix)]
    if let (Ok(a), Ok(b)) = (input.metadata(), output.metadata()) {
        use std::os::unix::fs::MetadataExt;
        if a.dev() == b.dev() && a.ino() == b.ino() {
            return true;
        }
    }
    let Ok(in_canon) = input.canonicalize() else {
        return false;
    };
    if let Ok(out_canon) = output.canonicalize() {
        return in_canon == out_canon;
    }
    if let (Some(parent), Some(name)) = (output.parent(), output.file_name()) {
        let parent_dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(parent_canon) = parent_dir.canonicalize() {
            return parent_canon.join(name) == in_canon;
        }
    }
    false
}

/// Refuse a derived output (preview, GLB, SVG, raster, redline) whose path resolves to a
/// drawing the request reads, through any spelling, symlink or hard link. Call it before
/// loading. A missing drawing passes, so the loader still reports `FileNotFound`.
pub(crate) fn refuse_source_overwrite(
    sources: &[&Path],
    output: &Path,
) -> Result<(), crate::CadError> {
    if sources
        .iter()
        .any(|source| source.exists() && same_target_path(source, output))
    {
        return Err(crate::CadError::invalid_args(format!(
            "OutputExists: refusing to overwrite source drawing {}; choose another output path",
            output.display()
        )));
    }
    Ok(())
}

/// Centralized publication gate executed BEFORE atomic target replacement (`persist`).
/// Any fidelity degradation (XREF resolution change, metadata loss, omitted records, proxy
/// format substitutions, version upgrade, or DWG diagnostics) uniformly refuses publication
/// when `strict_lossless` is enabled, keeping any pre-existing target untouched.
pub(crate) fn enforce_writeback_publication_gate(
    out_p: &Path,
    strict_lossless: bool,
    is_dwg_out: bool,
    allow_lossy_dwg: bool,
    degraded_reasons: &[String],
    readback_issues: &[String],
) -> Result<(), crate::CadError> {
    if strict_lossless && (!degraded_reasons.is_empty() || !readback_issues.is_empty()) {
        let mut all_reasons: Vec<String> = degraded_reasons.to_vec();
        if !readback_issues.is_empty() {
            all_reasons.push(format!("readback_diff({})", readback_issues.join(", ")));
        }
        return Err(crate::CadError::lossy_write_refused(format!(
            "refusing to publish '{}' under --strict-lossless ({}).",
            out_p.display(),
            all_reasons.join("; ")
        )));
    }
    if is_dwg_out && !allow_lossy_dwg && !readback_issues.is_empty() {
        return Err(crate::CadError::runtime(format!(
            "Readback would lose {}",
            readback_issues.join(", ")
        )));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PublishMode {
    /// Atomically replace an existing non-source target (e.g. `annotate`, `batch_frames`).
    Replace,
    /// Atomically publish only to a brand-new path (`persist_noclobber_with_umask`).
    CreateNew,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SourceGuard<'a> {
    pub path: &'a Path,
    pub version: Option<crate::cache_version::FileVersion>,
}

/// Unified writeback transaction: stages a native DWG/DXF into a sibling temp file,
/// calls `flush` + `sync_all`, rereads with zero `probe` errors, runs caller verification,
/// serializes publication per canonical target path under `WRITEBACK_LOCKS` (supporting
/// request cancellation), enforces `same_target_path` / source version invariants, applies
/// umask permissions without following symlinks, and atomically publishes.
///
/// Dropping an uncommitted transaction deletes the staged temp file without touching `target`.
pub(crate) struct WritebackTransaction<'a> {
    target: &'a Path,
    is_dwg: bool,
    mode: PublishMode,
    source: Option<SourceGuard<'a>>,
    staged: Option<tempfile::TempPath>,
    edit_source: Option<(&'a CadDocument, &'a std::collections::HashSet<acadrust::Handle>)>,
}

impl<'a> WritebackTransaction<'a> {
    pub(crate) fn new(target: &'a Path, is_dwg: bool, mode: PublishMode) -> Self {
        Self {
            target,
            is_dwg,
            mode,
            source: None,
            staged: None,
            edit_source: None,
        }
    }

    pub(crate) fn with_source(
        mut self,
        path: &'a Path,
        version: Option<crate::cache_version::FileVersion>,
    ) -> Self {
        self.source = Some(SourceGuard { path, version });
        self
    }

    pub(crate) fn with_edit_source(
        mut self,
        original: Option<&'a CadDocument>,
        labels: &'a std::collections::HashSet<acadrust::Handle>,
    ) -> Result<Self, crate::CadError> {
        if !labels.is_empty() && (!self.is_dwg || original.is_none() || self.source.is_none()) {
            return Err(crate::CadError::lossy_write_refused(
                "annotation labels require strict DWG storage",
            ));
        }
        self.edit_source = original.map(|doc| (doc, labels));
        Ok(self)
    }

    pub(crate) fn staged_path(&self) -> Option<&Path> {
        self.staged.as_deref()
    }

    fn verify_source_invariant(&self) -> Result<(), crate::CadError> {
        let Some(src) = self.source else {
            return Ok(());
        };
        if same_target_path(src.path, self.target) {
            return Err(crate::CadError::input_changed(
                "refusing to overwrite source drawing",
            ));
        }
        if let Some(expected_ver) = src.version {
            let current = crate::cache_version::FileVersion::read(src.path, None)?;
            if !expected_ver.same_content(current) {
                return Err(crate::CadError::input_changed(
                    "original drawing changed during writeback",
                ));
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn stage_with_writer(
        &mut self,
        write: impl FnOnce(&mut std::io::BufWriter<&mut fs::File>) -> Result<(), crate::CadError>,
        verify: impl FnOnce(&CadDocument) -> Result<(), crate::CadError>,
    ) -> Result<(), crate::CadError> {
        let policy = StagePolicy {
            is_dwg: self.is_dwg,
            allowed_invalid: None,
            encode_budget: None,
            expected: None,
            storage: None,
            native: None,
        };
        self.stage_with_policy(write, policy, verify)
    }

    fn stage_with_policy(
        &mut self,
        write: impl FnOnce(&mut std::io::BufWriter<&mut fs::File>) -> Result<(), crate::CadError>,
        policy: StagePolicy<'_>,
        verify: impl FnOnce(&CadDocument) -> Result<(), crate::CadError>,
    ) -> Result<(), crate::CadError> {
        if let Some(src) = self.source {
            if same_target_path(src.path, self.target) {
                return Err(crate::CadError::runtime(
                    "Refusing to overwrite original CAD file",
                ));
            }
        }
        let path = stage_drawing_inner(self.target, policy, write, verify)?;
        self.staged = Some(path);
        Ok(())
    }

    pub(crate) fn stage_document(
        &mut self,
        doc: &CadDocument,
        verify: impl FnOnce(&CadDocument) -> Result<(), crate::CadError>,
    ) -> Result<(), crate::CadError> {
        self.stage_document_with_allowed_invalid(doc, None, verify)
    }

    pub(crate) fn stage_document_with_allowed_invalid(
        &mut self,
        doc: &CadDocument,
        allowed_invalid: Option<&std::collections::HashSet<acadrust::Handle>>,
        verify: impl FnOnce(&CadDocument) -> Result<(), crate::CadError>,
    ) -> Result<(), crate::CadError> {
        self.stage_document_with_encode_budget(doc, allowed_invalid, None, verify)
    }

    pub(crate) fn stage_document_with_encode_budget(
        &mut self,
        doc: &CadDocument,
        allowed_invalid: Option<&std::collections::HashSet<acadrust::Handle>>,
        encode_budget: Option<crate::memory_budget::Reservation<'_>>,
        verify: impl FnOnce(&CadDocument) -> Result<(), crate::CadError>,
    ) -> Result<(), crate::CadError> {
        refuse_duplicate_entity_handles(doc)?;
        let is_dwg = self.is_dwg;
        let storage = match (is_dwg, self.source, self.edit_source) {
            (true, Some(src), Some((original, labels))) => {
                self.verify_source_invariant()?;
                annotation_storage::prepare(src.path, original, doc, labels)?
            }
            _ => None,
        };
        let encoded = storage.as_ref().map_or(doc, |s| &s.doc);
        // An R2010+ DWG holds a table's content in its record, not in the DXF
        // roundtrip carriers the pinned acadrust would still write (#853).
        let native = if is_dwg {
            table_roundtrip::prepare(encoded)?
        } else {
            None
        };
        let encoded = native.as_ref().map_or(encoded, |n| &n.doc);
        // A DXF links the FIELD of a table cell from a DWG before R2010 in
        // group 344, which the pinned acadrust writes from the cell content
        // only, never from the cell's value handle (#1323).
        let linked = if is_dwg {
            None
        } else {
            table_fields::prepare(encoded)?
        };
        let encoded = linked.as_ref().map_or(encoded, |l| &l.doc);
        let policy = StagePolicy {
            is_dwg,
            allowed_invalid,
            encode_budget,
            expected: Some(doc),
            storage: storage.as_ref(),
            native: native.as_ref(),
        };
        self.stage_with_policy(
            |writer| {
                if is_dwg {
                    DwgWriter::write_to_writer(writer, encoded)
                        .map_err(|e| crate::CadError::runtime(format!("DWG writer: {e}")))
                } else {
                    DxfWriter::new(encoded)
                        .write_to_writer(writer)
                        .map_err(|e| crate::CadError::runtime(format!("DXF writer: {e}")))
                }
            },
            policy,
            |read| {
                crate::drawing::lineage::verify(doc, read)?;
                if is_dwg && doc.dwg_source_version == Some(doc.version) {
                    dwg::verify(doc, read)?;
                }
                if !is_dwg {
                    table_fields::verify(doc, read)?;
                }
                verify(read)
            },
        )?;
        if is_dwg {
            let staged = self.staged.take().ok_or_else(|| {
                crate::CadError::runtime("No staged DWG for inventory check")
            })?;
            inventory::staged(&staged, encoded)?;
            self.staged = Some(staged);
        }
        Ok(())

    }

    pub(crate) fn verify_source_and_abort(mut self) -> Result<(), crate::CadError> {
        self.verify_source_invariant()?;
        self.staged.take();
        Ok(())
    }

    pub(crate) fn commit(
        mut self,
        before_publish: impl FnOnce() -> Result<(), crate::CadError>,
    ) -> Result<String, crate::CadError> {
        let Some(staged) = self.staged.take() else {
            return Err(crate::CadError::runtime(
                "Writeback transaction has no staged file to commit",
            ));
        };
        let mode_str = match self.mode {
            PublishMode::Replace => "replace",
            PublishMode::CreateNew => "create",
        };
        let fmt_str = if self.is_dwg { "dwg" } else { "dxf" };
        let res = match self.mode {
            PublishMode::Replace => {
                let key = normalized_target_lock_key(self.target);
                let lock = WRITEBACK_LOCKS.acquire(&key);
                let _guard = crate::cache_version::wait_for_key(&lock)?;
                let token = crate::cache_version::FileVersion::read(&staged, None)?.token();
                self.verify_source_invariant()?;
                before_publish()?;
                crate::cache_version::check_cancelled()?;
                crate::cache_version::persist_temp_path_with_umask(staged, self.target)
                    .map_err(|e| crate::CadError::runtime(format!("Annotation replace failed: {}", e.error)))?;
                Ok(token)
            }
            PublishMode::CreateNew => publish_new(staged, self.target, || {
                self.verify_source_invariant()?;
                before_publish()
            }),
        };
        match &res {
            Ok(_) => {
                crate::cad_flow_step!(
                    "write.commit",
                    format!(
                        "{mode_str},{fmt_str},{}",
                        crate::cad_trace::compact_path(&self.target.to_string_lossy())
                    ),
                    format!("ok,bytes={}", fs::metadata(self.target).map_or(0, |m| m.len()))
                );
            }
            Err(err) => {
                crate::cad_flow_step!(
                    "write.commit",
                    format!(
                        "{mode_str},{fmt_str},{}",
                        crate::cad_trace::compact_path(&self.target.to_string_lossy())
                    ),
                    format!("ERR:{}", err.code().as_str())
                );
            }
        }
        res
    }
}

/// Single-call strongly-typed writeback gate used by native CAD writers.
pub(crate) fn publish_document_checked_typed(
    target: &Path,
    is_dwg: bool,
    mode: PublishMode,
    source: Option<SourceGuard<'_>>,
    doc: &CadDocument,
    verify: impl FnOnce(&CadDocument) -> Result<(), crate::CadError>,
) -> Result<String, crate::CadError> {
    let mut tx = WritebackTransaction::new(target, is_dwg, mode);
    if let Some(src) = source {
        tx = tx.with_source(src.path, src.version);
    }
    tx.stage_document(doc, verify)?;
    tx.commit(|| Ok(()))
}

/// Compatibility `Result<String, String>` wrapper for untouched writers (`drawing::create`, `batch_frames`).
pub(crate) fn publish_document_checked(
    target: &Path,
    is_dwg: bool,
    mode: PublishMode,
    source: Option<SourceGuard<'_>>,
    doc: &CadDocument,
    verify: impl FnOnce(&CadDocument) -> Result<(), String>,
) -> Result<String, String> {
    publish_document_checked_typed(target, is_dwg, mode, source, doc, |reread| {
        verify(reread).map_err(crate::CadError::from)
    })
    .map_err(String::from)
}

#[cfg(test)]
pub(crate) fn publish_annotation(
    source: &Path,
    version: crate::cache_version::FileVersion,
    target: &Path,
    is_dwg: bool,
    write: impl FnOnce(&mut std::io::BufWriter<&mut fs::File>) -> Result<(), String>,
    verify: impl FnOnce(&CadDocument) -> Result<(), crate::CadError>,
) -> Result<(), String> {
    let mut tx = WritebackTransaction::new(target, is_dwg, PublishMode::Replace)
        .with_source(source, Some(version));
    tx.stage_with_writer(|w| write(w).map_err(crate::CadError::from), verify)
        .map_err(String::from)?;
    tx.commit(|| Ok(())).map(|_| ()).map_err(String::from)
}

/// Refuse a document whose records do not carry pairwise distinct handles (#1204).
///
/// A handle is the record's identity in both formats: the DXF writer emits both records
/// under one group code 5, and the DWG writer keeps only one object per handle. Every
/// lookup by handle (`get_entity`, edits, `rawEntities`, the readback checks) reaches one
/// of them only, so no readback can prove that the other was written intact.
///
/// Entities with their sub-records, block records, the entries of every symbol table,
/// each table's own control record and the objects all share one handle space.
///
/// The refusal names the kind of both records, so two entities read
/// `Duplicate entity handle 0x32: an earlier entity already carries it`.
fn refuse_duplicate_entity_handles(doc: &CadDocument) -> Result<(), crate::CadError> {
    use acadrust::{EntityType, Handle};
    let mut seen: std::collections::HashMap<Handle, &'static str> =
        std::collections::HashMap::new();
    let mut check = |handle: Handle, kind: &'static str| -> Result<(), crate::CadError> {
        if handle.is_null() {
            return Ok(());
        }
        match seen.entry(handle) {
            std::collections::hash_map::Entry::Occupied(first) => {
                Err(crate::CadError::lossy_write_refused(format!(
                    "Duplicate {kind} handle {handle}: an earlier {} already carries it, so the written drawing could not keep both",
                    first.get()
                )))
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(kind);
                Ok(())
            }
        }
    };
    for entity in doc.entities() {
        check(entity.common().handle, "entity")?;
        if let Some(ins) = cad_kernel::as_insert(entity) {
            for attr in &ins.attributes {
                check(attr.common.handle, "insert attribute")?;
            }
            if let Some(h) = ins.seqend_handle {
                check(h, "insert seqend")?;
            }
            continue;
        }
        match entity {
            EntityType::Polyline2D(poly) => {
                for v in &poly.vertices {
                    check(v.handle, "polyline2d vertex")?;
                }
                if let Some(h) = poly.seqend_handle {
                    check(h, "polyline2d seqend")?;
                }
            }
            EntityType::Polyline3D(poly) => {
                for v in &poly.vertices {
                    check(v.handle, "polyline3d vertex")?;
                }
                if let Some(h) = poly.seqend_handle {
                    check(h, "polyline3d seqend")?;
                }
            }
            EntityType::PolyfaceMesh(mesh) => {
                for v in &mesh.vertices {
                    check(v.common.handle, "polyface vertex")?;
                }
                for f in &mesh.faces {
                    check(f.common.handle, "polyface face")?;
                }
                if let Some(h) = mesh.seqend_handle {
                    check(h, "polyface seqend")?;
                }
            }
            EntityType::PolygonMesh(mesh) => {
                for v in &mesh.vertices {
                    check(v.common.handle, "polygon mesh vertex")?;
                }
                if let Some(h) = mesh.seqend_handle {
                    check(h, "polygon mesh seqend")?;
                }
            }
            _ => {}
        }
    }
    for br in doc.block_records.iter() {
        check(br.handle, "block record")?;
        check(br.block_entity_handle, "block header")?;
        check(br.block_end_handle, "block end")?;
    }
    for h in doc
        .layers
        .iter()
        .map(|e| e.handle)
        .chain(doc.line_types.iter().map(|e| e.handle))
        .chain(doc.text_styles.iter().map(|e| e.handle))
        .chain(doc.dim_styles.iter().map(|e| e.handle))
        .chain(doc.app_ids.iter().map(|e| e.handle))
        .chain(doc.views.iter().map(|e| e.handle))
        .chain(doc.vports.iter().map(|e| e.handle))
        .chain(doc.ucss.iter().map(|e| e.handle))
        // The R13-R2000 viewport-entity table: the DWG writer emits each record under its
        // own handle, as it does the entries of the eight symbol tables above.
        .chain(doc.vx_table.iter().map(|e| e.handle))
    {
        check(h, "table entry")?;
    }
    // Each table's own control record: the DXF writer emits it under group code 5 in
    // `write_table_header` and the DWG writer under its handle in `write_table_control`.
    // DXF reads reassign colliding control handles in `resolve_references`, but DWG reads
    // and API-built documents keep whatever the control carries.
    for h in [
        doc.layers.handle(),
        doc.line_types.handle(),
        doc.text_styles.handle(),
        doc.dim_styles.handle(),
        doc.app_ids.handle(),
        doc.views.handle(),
        doc.vports.handle(),
        doc.ucss.handle(),
        doc.block_records.handle(),
        doc.vx_table.handle(),
    ] {
        check(h, "table")?;
    }
    // `objects` is a hash map whose walk order changes from one document to the next:
    // walk it in handle order so the refusal names the same record on every run.
    let mut object_handles: Vec<Handle> = doc.objects.keys().copied().collect();
    object_handles.sort_unstable();
    for h in object_handles {
        check(h, "object")?;
    }
    Ok(())
}

/// A decoded document cannot prove preservation of records absent from the IR.
pub(crate) fn incomplete_source(probe: &crate::doc_loader::ProbeInfo) -> bool {
    probe.skipped_records != 0
        || probe.recovered_errors != 0
        || probe.invalid_entities != 0
        || probe.unknown_entities != 0
}

pub(crate) fn check_readback_invalid_policy(
    reread: &CadDocument,
    probe: &crate::doc_loader::ProbeInfo,
    allowed_invalid: Option<&std::collections::HashSet<acadrust::Handle>>,
) -> Result<(), crate::CadError> {
    if probe.recovered_errors > 0 || probe.skipped_records > 0 {
        return Err(crate::CadError::runtime(format!(
            "Annotation readback failed (recovered={}, skipped={}, invalid={})",
            probe.recovered_errors, probe.skipped_records, probe.invalid_entities
        )));
    }
    if probe.invalid_entities == 0 {
        return Ok(());
    }
    let Some(allowed) = allowed_invalid else {
        return Err(crate::CadError::runtime(format!(
            "Annotation readback failed (recovered=0, skipped=0, invalid={})",
            probe.invalid_entities
        )));
    };
    for ent in reread.entities() {
        let h = ent.common().handle;
        if crate::text_decode::entity_has_invalid_coords(ent) && !allowed.contains(&h) {
            return Err(crate::CadError::lossy_write_refused(format!(
                "Annotation readback introduced invalid entity {:X}",
                h.value()
            )));
        }
    }
    Ok(())
}

struct StagePolicy<'a> {
    is_dwg: bool,
    allowed_invalid: Option<&'a std::collections::HashSet<acadrust::Handle>>,
    encode_budget: Option<crate::memory_budget::Reservation<'a>>,
    /// Document being written, used to verify the DWG code page and restore synthesized R12 handles.
    expected: Option<&'a CadDocument>,
    storage: Option<&'a annotation_storage::Storage>,
    /// Table roundtrip carriers the encoder left out of an R2010+ DWG.
    native: Option<&'a table_roundtrip::Native>,
}

/// Only the immutable cad.open handle may publish an unchanged source snapshot.
pub(crate) fn publish_dwg_snapshot(
    source: &Path,
    target: &Path,
    version: crate::cache_version::FileVersion,
    size: u64,
) -> Result<String, crate::CadError> {
    use std::io::{Read, Write};
    let mut tx = WritebackTransaction::new(target, true, PublishMode::CreateNew)
        .with_source(source, Some(version));
    tx.verify_source_invariant()?;
    let io_error = |e: std::io::Error| crate::CadError::runtime(format!("DWG snapshot: {e}"));
    let tmp = stage_bytes(target, true, |writer| {
        let mut input = fs::File::open(source).map_err(io_error)?.take(size.saturating_add(1));
        let mut buf = vec![0; 64 * 1024];
        loop {
            crate::cache_version::check_cancelled_typed()?;
            let n = input.read(&mut buf).map_err(io_error)?;
            if n == 0 { break; }
            writer.write_all(&buf[..n]).map_err(io_error)?;
        }
        Ok(())
    })?;
    if !version.same_content(crate::cache_version::FileVersion::read(tmp.path(), None)?) {
        return Err(crate::CadError::input_changed("DWG snapshot differs from opened file"));
    }
    tx.staged = Some(tmp.into_temp_path());
    tx.commit(|| Ok(()))
}

fn stage_bytes(
    target: &Path,
    is_dwg: bool,
    write: impl FnOnce(&mut std::io::BufWriter<&mut fs::File>) -> Result<(), crate::CadError>,
) -> Result<tempfile::NamedTempFile, crate::CadError> {
    use crate::cache_version::check_cancelled;
    use std::io::Write;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| crate::CadError::runtime(format!("Annotation directory: {e}")))?;
    check_cancelled()?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".cad-review-")
        .suffix(if is_dwg { ".dwg" } else { ".dxf" })
        .tempfile_in(parent)
        .map_err(|e| crate::CadError::runtime(format!("Annotation temporary file: {e}")))?;
    {
        let mut writer = std::io::BufWriter::new(tmp.as_file_mut());
        write(&mut writer)?;
        writer
            .flush()
            .map_err(|e| crate::CadError::runtime(format!("Annotation flush: {e}")))?;
    }
    check_cancelled()?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| crate::CadError::runtime(format!("Annotation sync: {e}")))?;
    Ok(tmp)
}

fn stage_drawing_inner(
    target: &Path,
    policy: StagePolicy<'_>,
    write: impl FnOnce(&mut std::io::BufWriter<&mut fs::File>) -> Result<(), crate::CadError>,
    verify: impl FnOnce(&CadDocument) -> Result<(), crate::CadError>,
) -> Result<tempfile::TempPath, crate::CadError> {
    use crate::cache_version::check_cancelled;
    let tmp = stage_bytes(target, policy.is_dwg, write)?;
    // Release the transient encoder reservation before parsing the staged file back into memory.
    drop(policy.encode_budget);
    let path = tmp.into_temp_path();
    {
        let (mut reread, probe) = crate::load_cad_doc(&path)
            .map_err(|e| crate::CadError::runtime(format!("Annotation readback failed: {e}")))?;
        check_readback_invalid_policy(&reread, &probe, policy.allowed_invalid)?;
        if let (true, Some(expected)) = (policy.is_dwg, policy.expected) {
            fidelity::verify_code_page(expected, &reread)?;
            r12_handles::restore_synthesized_handles(expected, &mut reread);
            // Undo the encoder's forms in reverse order of `stage`: the table
            // carriers were left out last (from the annotation storage form),
            // so they come back first.
            if let Some(native) = policy.native {
                native.align(expected, &mut reread)?;
            }
            if let Some(storage) = policy.storage {
                storage.align(expected, &mut reread)?;
            }
        }
        verify(&reread)?;
    }
    check_cancelled()?;
    Ok(path)
}

pub(crate) fn publish_new(
    path: tempfile::TempPath,
    target: &Path,
    check_source: impl FnOnce() -> Result<(), crate::CadError>,
) -> Result<String, crate::CadError> {
    let key = normalized_target_lock_key(target);
    let lock = WRITEBACK_LOCKS.acquire(&key);
    let _guard = crate::cache_version::wait_for_key(&lock)?;
    let token = crate::cache_version::FileVersion::read(&path, None)?.token();
    check_source()?;
    crate::cache_version::check_cancelled()?;
    crate::cache_version::persist_noclobber_with_umask(path, target)
        .map_err(|e| crate::CadError::runtime(format!("Drawing publication failed: {}", e.error)))?;
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_lines(first: u64, second: u64) -> CadDocument {
        use acadrust::{EntityType, Handle, Line};
        let mut doc = CadDocument::with_version(acadrust::DxfVersion::AC1015);
        for (handle, x) in [(first, 0.0), (second, 10.0)] {
            let mut line = Line::from_coords(x, 0.0, 0.0, x + 1.0, 1.0, 0.0);
            line.common.handle = Handle::new(handle);
            doc.add_entity(EntityType::Line(line)).unwrap();
        }
        doc
    }

    #[test]
    fn stage_document_refuses_duplicate_entity_handles_before_writing() {
        let dup = two_lines(0x4000, 0x4000);
        assert_eq!(dup.entities().count(), 2, "the document holds both records");
        for name in ["dup.dxf", "dup.dwg"] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join(name);
            let mut verified = false;
            let mut tx =
                WritebackTransaction::new(&target, name.ends_with(".dwg"), PublishMode::CreateNew);
            let err = tx
                .stage_document(&dup, |_| {
                    verified = true;
                    Ok(())
                })
                .expect_err("duplicate entity handles must be refused");
            assert_eq!(err.code(), crate::CadErrorCode::LossyWriteRefused, "{err}");
            assert!(
                err.to_string().contains(
                    "Duplicate entity handle 0x4000: an earlier entity already carries it"
                ),
                "{err}"
            );
            assert!(!verified, "the refusal comes before any write or readback");
            assert!(tx.staged_path().is_none() && !target.exists());
        }
    }

    #[test]
    fn stage_document_accepts_distinct_entity_handles() {
        for (first, second) in [(0x4000, 0x4001), (0x4001, 0x4000)] {
            let doc = two_lines(first, second);
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("ok.dxf");
            let mut tx = WritebackTransaction::new(&target, false, PublishMode::CreateNew);
            tx.stage_document(&doc, |read| {
                let handles: std::collections::BTreeSet<u64> =
                    read.entities().map(|e| e.common().handle.value()).collect();
                assert_eq!(handles, [0x4000, 0x4001].into_iter().collect());
                Ok(())
            })
            .expect("distinct handles stage normally");
            tx.commit(|| Ok(())).expect("publish");
            assert!(target.exists());
        }
    }

    #[test]
    fn stage_document_refuses_duplicate_subentity_and_block_handles() {
        use acadrust::entities::{AttributeEntity, Insert};
        use acadrust::{EntityType, Handle};

        let mut doc = two_lines(0x4100, 0x4101);
        let mut ins = Insert::new("NONEXIST", acadrust::Vector3::ZERO);
        let mut attr = AttributeEntity::new("TAG".to_string(), "VAL".to_string());
        attr.common.handle = Handle::new(0x4100);
        ins.attributes.push(attr);
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let dup_attr_path = dir.path().join("dup_attr.dxf");
        let mut tx = WritebackTransaction::new(&dup_attr_path, false, PublishMode::CreateNew);
        let err = tx
            .stage_document(&doc, |_| Ok(()))
            .expect_err("dup attrib handle must be refused");
        assert_eq!(err.code(), crate::CadErrorCode::LossyWriteRefused, "{err}");
        assert!(
            err.to_string().contains(
                "Duplicate insert attribute handle 0x4100: an earlier entity already carries it"
            ),
            "{err}"
        );
        assert!(!dup_attr_path.exists());

        let mut doc_blk = two_lines(0x4200, 0x4201);
        if let Some(br) = doc_blk.block_records.get_mut("*Model_Space") {
            br.block_entity_handle = Handle::new(0x4200);
        }
        let dup_blk_path = dir.path().join("dup_blk.dxf");
        let mut tx_blk = WritebackTransaction::new(&dup_blk_path, false, PublishMode::CreateNew);
        let err_blk = tx_blk
            .stage_document(&doc_blk, |_| Ok(()))
            .expect_err("dup block handle must be refused");
        assert_eq!(err_blk.code(), crate::CadErrorCode::LossyWriteRefused, "{err_blk}");
        assert!(
            err_blk.to_string().contains(
                "Duplicate block header handle 0x4200: an earlier entity already carries it"
            ),
            "{err_blk}"
        );
        assert!(!dup_blk_path.exists());
    }

    #[test]
    fn duplicate_object_handles_are_refused_in_handle_order() {
        let fresh = CadDocument::with_version(acadrust::DxfVersion::AC1015);
        refuse_duplicate_entity_handles(&fresh).expect("a new document has distinct handles");
        // Each document seeds its own object map, so its walk order differs from run to run.
        for _ in 0..32 {
            let mut doc = CadDocument::with_version(acadrust::DxfVersion::AC1015);
            let mut keys: Vec<acadrust::Handle> = doc.objects.keys().copied().collect();
            keys.sort_unstable();
            assert!(keys.len() >= 2, "a new R2000 document carries several objects: {keys:?}");
            let (low, high) = (keys[0], keys[keys.len() - 1]);
            doc.layers.iter_mut().next().expect("layer 0").handle = high;
            doc.line_types.iter_mut().next().expect("a linetype").handle = low;
            let err = refuse_duplicate_entity_handles(&doc)
                .expect_err("objects sharing table entry handles must be refused");
            assert_eq!(err.code(), crate::CadErrorCode::LossyWriteRefused, "{err}");
            assert!(
                err.to_string().contains(&format!(
                    "Duplicate object handle {low}: an earlier table entry already carries it"
                )),
                "the lowest colliding object is named first: {err}"
            );
        }
    }

    #[test]
    fn duplicate_vx_table_entry_handles_are_refused() {
        let with_vx = |handle: u64| {
            let mut doc = two_lines(0x4300, 0x4301);
            let mut record = acadrust::tables::VxTableRecord::new("1");
            record.handle = acadrust::Handle::new(handle);
            doc.vx_table.add(record).expect("a new document has no VX record");
            doc
        };
        refuse_duplicate_entity_handles(&with_vx(0x4302))
            .expect("a VX record with its own handle stages normally");

        let dup = with_vx(0x4301);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("dup_vx.dwg");
        let mut tx = WritebackTransaction::new(&target, true, PublishMode::CreateNew);
        let err = tx
            .stage_document(&dup, |_| Ok(()))
            .expect_err("a VX record sharing an entity handle must be refused");
        assert_eq!(err.code(), crate::CadErrorCode::LossyWriteRefused, "{err}");
        assert!(
            err.to_string().contains(
                "Duplicate table entry handle 0x4301: an earlier entity already carries it"
            ),
            "{err}"
        );
        assert!(tx.staged_path().is_none() && !target.exists());
    }

    #[test]
    fn table_control_handles_take_part_in_the_check() {
        use acadrust::DxfVersion;
        for version in [
            DxfVersion::AC1015,
            DxfVersion::AC1018,
            DxfVersion::AC1024,
            DxfVersion::AC1032,
        ] {
            let fresh = CadDocument::with_version(version);
            if let Err(e) = refuse_duplicate_entity_handles(&fresh) {
                panic!("a new {version:?} document has distinct handles: {e}");
            }
        }

        // A control sharing an entity's handle: both writers emit the control under it.
        for name in ["dup_ctrl.dxf", "dup_ctrl.dwg"] {
            let mut doc = two_lines(0x4400, 0x4401);
            doc.layers.set_handle(acadrust::Handle::new(0x4401));
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join(name);
            let mut tx =
                WritebackTransaction::new(&target, name.ends_with(".dwg"), PublishMode::CreateNew);
            let err = tx
                .stage_document(&doc, |_| Ok(()))
                .expect_err("a table control sharing an entity handle must be refused");
            assert_eq!(err.code(), crate::CadErrorCode::LossyWriteRefused, "{err}");
            assert!(
                err.to_string().contains(
                    "Duplicate table handle 0x4401: an earlier entity already carries it"
                ),
                "{err}"
            );
            assert!(tx.staged_path().is_none() && !target.exists());
        }

        // Two controls sharing one handle, the VX control included.
        let mut doc = two_lines(0x4500, 0x4501);
        let ucs = doc.ucss.handle();
        assert!(!ucs.is_null(), "a new document gives the UCS control a handle");
        doc.vx_table.set_handle(ucs);
        let err = refuse_duplicate_entity_handles(&doc)
            .expect_err("two table controls sharing a handle must be refused");
        assert!(
            err.to_string().contains(&format!(
                "Duplicate table handle {ucs}: an earlier table already carries it"
            )),
            "{err}"
        );

        // A control sharing a table entry's handle.
        let mut doc = two_lines(0x4600, 0x4601);
        let layer0 = doc.layers.iter().next().expect("layer 0").handle;
        doc.line_types.set_handle(layer0);
        let err = refuse_duplicate_entity_handles(&doc)
            .expect_err("a table control sharing an entry handle must be refused");
        assert!(
            err.to_string().contains(&format!(
                "Duplicate table handle {layer0}: an earlier table entry already carries it"
            )),
            "{err}"
        );
    }

    #[test]
    fn code_page_drift_rejects_staging_before_publication() {
        use acadrust::DxfVersion;
        for (version, changed) in [
            (DxfVersion::AC1015, "GB2312"),
            (DxfVersion::AC1018, "GB2312"),
            (DxfVersion::AC1021, "ANSI_1252"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("review.dwg");
            fs::write(&target, b"previous contents").unwrap();
            let mut expected = CadDocument::with_version(version);
            expected.header.code_page = "ANSI_936".into();
            let mut damaged = expected.clone();
            damaged.header.code_page = changed.into();
            assert!(verify_doc_settings(&expected, &damaged).is_err());
            assert!(writeback_differences(&expected, &damaged)
                .iter()
                .any(|issue| issue.contains("code_page(")));
            let policy = StagePolicy {
                is_dwg: true,
                allowed_invalid: None,
                encode_budget: None,
                storage: None,
                native: None,
                expected: Some(&expected),
            };
            let err = stage_drawing_inner(
                &target,
                policy,
                |writer| {
                    DwgWriter::write_to_writer(writer, &damaged)
                        .map_err(|e| crate::CadError::runtime(e.to_string()))
                },
                |_| panic!("caller verification must not run after a code page change"),
            )
            .unwrap_err();
            assert!(err.to_string().contains("code_page("), "{err}");
            assert_eq!(fs::read(target).unwrap(), b"previous contents");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn stage_document_releases_encode_budget_before_readback() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("staged.dxf");
        let doc = CadDocument::with_version(acadrust::DxfVersion::AC1027);
        let sentinel_bytes = 512 * 1024 * 1024usize;
        let encode_budget =
            crate::memory_budget::reserve("test encode buffer", sentinel_bytes).unwrap();
        let mut observed_during_write = 0usize;
        let mut observed_during_readback = 0usize;
        let policy = StagePolicy {
            is_dwg: false,
            allowed_invalid: None,
            encode_budget: Some(encode_budget),
            expected: None,
            storage: None,
            native: None,
        };
        let _staged = stage_drawing_inner(
            &target,
            policy,
            |writer| {
                observed_during_write = crate::memory_budget::current_total_reserved();
                DxfWriter::new(&doc)
                    .write_to_writer(writer)
                    .map_err(|e| crate::CadError::runtime(format!("DXF writer: {e}")))
            },
            |_reread| {
                observed_during_readback = crate::memory_budget::current_total_reserved();
                Ok(())
            },
        )
        .unwrap();
        assert!(
            observed_during_write >= sentinel_bytes,
            "encode budget must stay live during write (got {observed_during_write})"
        );
        assert!(
            observed_during_write >= observed_during_readback.saturating_add(sentinel_bytes / 2),
            "encode budget must be released before readback (write={observed_during_write}, readback={observed_during_readback})"
        );
    }
}
