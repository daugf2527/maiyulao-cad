//! Strict host edits preserve the external graph. A missing sibling may remain
//! missing, but publishing the host must never create or redirect its binding.
use crate::{
    cache_version::{accept_expected, FileVersion},
    fidelity_ext::{
        collect_xref_status_rs, current_xref_sandbox_policy, is_xref_block, resolve_xrefs_tracked,
        XrefDependencies, XrefStatusItem,
    },
    writeback::{same_target_path, WritebackTransaction},
    CadError,
};
use acadrust::{tables::TableEntry, CadDocument, DxfVersion, EntityType};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct HostRefs {
    refs: Vec<XrefStatusItem>,
    host: PathBuf,
    deps: XrefDependencies,
}

fn refuse(reason: &str) -> CadError {
    CadError::invalid_args(format!(
        "strict edits with external references require {reason}"
    ))
}

fn directory(path: &Path) -> Result<PathBuf, CadError> {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|_| refuse("a known host directory"))
}

fn check_sibling(
    item: &XrefStatusItem,
    target: &Path,
    dir: &Path,
) -> Result<Option<PathBuf>, CadError> {
    let raw = item.raw_xref_path.replace('\\', "/");
    let name = raw.strip_prefix("./").unwrap_or(&raw);
    let output = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| refuse("a named output"))?;
    if item.blocked_by_sandbox
        || name.contains(['/', ':'])
        || name.trim() != name
        || !Path::new(name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("dwg"))
        || name.to_lowercase() == output.to_lowercase()
    {
        return Err(refuse("a distinct sibling DWG for each reference"));
    }
    let file = dir.join(name);
    match file.symlink_metadata() {
        Ok(meta)
            if meta.is_file()
                && item
                    .resolved_path
                    .as_deref()
                    .is_some_and(|p| Path::new(p) == file) =>
        {
            Ok(Some(file))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !item.found => Ok(None),
        _ => Err(refuse("unambiguous sibling resolution")),
    }
}

impl HostRefs {
    pub(super) fn capture(
        doc: &CadDocument,
        source: &Path,
        target: &Path,
        refs: Vec<XrefStatusItem>,
    ) -> Result<Self, CadError> {
        if refs.is_empty() {
            return Ok(Self::default());
        }
        let dir = directory(source)?;
        if dir != directory(target)?
            || source.is_symlink()
            || !source
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dwg"))
            || doc.version < DxfVersion::AC1021
        {
            return Err(refuse("same-directory modern DWG output"));
        }
        let host = source
            .canonicalize()
            .map_err(|_| refuse("a known source"))?;
        for item in &refs {
            if check_sibling(item, target, &dir)?.is_some_and(|file| same_target_path(&host, &file))
            {
                return Err(refuse("a separate host and reference"));
            }
        }
        let policy = current_xref_sandbox_policy(&host);
        let mut deps = XrefDependencies::default();
        // Only direct children are supported. Do not follow a child's references.
        let children = resolve_xrefs_tracked(doc, &host, 1, &policy, Some(&mut deps), None);
        if deps.incomplete
            || children.len() != refs.iter().filter(|item| item.found).count()
            || children
                .iter()
                .any(|child| child.doc.block_records.iter().any(is_xref_block))
            || !deps.is_current(&policy)
        {
            return Err(refuse("stable direct references without nested drawings"));
        }
        Ok(Self { refs, host, deps })
    }

    pub(super) fn check_snapshot(
        &self,
        version: FileVersion,
        expected: &str,
    ) -> Result<(), CadError> {
        if self.refs.is_empty() {
            if version.token() != expected {
                return Err(CadError::input_changed(
                    "query --instances again before editing",
                ));
            }
        } else {
            let policy = current_xref_sandbox_policy(&self.host);
            let (current, legacy) = self.deps.identity(version, &policy, &self.host);
            accept_expected(expected, current, legacy.as_deref())?;
        }
        Ok(())
    }

    pub(super) fn verify(&self, original: &CadDocument, doc: &CadDocument) -> Result<(), CadError> {
        if self.refs.is_empty() {
            return Ok(());
        }
        if !same_symbols(original, doc)
            || !protected_entities_match(original, doc)?
            || !protected_entities_match(doc, original)?
        {
            return Err(CadError::lossy_write_refused(
                "external reference definition, dependency or placement changed",
            ));
        }
        Ok(())
    }

    pub(super) fn finish(
        &self,
        tx: WritebackTransaction<'_>,
        original: &CadDocument,
        target: &Path,
        dry_run: bool,
    ) -> Result<Option<String>, CadError> {
        if self.refs.is_empty() {
            return if dry_run {
                tx.verify_source_and_abort()?;
                Ok(None)
            } else {
                tx.commit(|| Ok(())).map(Some)
            };
        }
        let policy = current_xref_sandbox_policy(&self.host);
        let recheck = || {
            let dir = directory(target)?;
            if self.host.parent() != Some(dir.as_path())
                || collect_xref_status_rs(original, target) != self.refs
                || !self.deps.is_current(&policy)
            {
                return Err(CadError::input_changed(
                    "external reference changed during edit",
                ));
            }
            for item in &self.refs {
                check_sibling(item, target, &dir)?;
            }
            Ok(())
        };
        if dry_run {
            recheck()?;
            tx.verify_source_and_abort()?;
            return Ok(None);
        }
        // The host is the root key of the closure. Its filename is immaterial
        // as long as the parent directory and every dependency are unchanged.
        let staged = tx
            .staged_path()
            .ok_or_else(|| CadError::runtime("missing staged drawing"))?;
        let version = FileVersion::read(staged, None)?;
        let id = self.deps.doc_id(version, &policy, &self.host);
        tx.commit(recheck)?;
        Ok(Some(id))
    }

    pub(super) fn report(&self, response: &mut Value) {
        if !self.refs.is_empty() {
            response["host_xrefs"] = json!({
                "preserved": self.refs.len(),
                "missing": self.refs.iter().filter(|r| !r.found).count(),
            });
        }
    }
}

fn same_symbols(a: &CadDocument, b: &CadDocument) -> bool {
    // Compare both membership and complete records, including layer ownership,
    // unload/overlay flags, saved path, block handles and reverse INSERT links.
    fn same<'a, T: TableEntry + PartialEq + 'a>(
        left: impl Iterator<Item = &'a T>,
        right: impl Iterator<Item = &'a T>,
        protected: impl Fn(&T) -> bool,
    ) -> bool {
        left.filter(|v| protected(v) || v.name().contains('|'))
            .eq(right.filter(|v| protected(v) || v.name().contains('|')))
    }
    same(a.block_records.iter(), b.block_records.iter(), |v| {
        is_xref_block(v) || v.flags.is_external
    }) && same(a.layers.iter(), b.layers.iter(), |v| {
        v.flags.xref_dependent || !v.xref_block_record_handle.is_null()
    }) && same(a.line_types.iter(), b.line_types.iter(), |v| {
        v.xref_dependent || !v.xref_block_record_handle.is_null()
    }) && same(a.text_styles.iter(), b.text_styles.iter(), |v| {
        v.xref_dependent || !v.xref_block_record_handle.is_null()
    }) && same(a.dim_styles.iter(), b.dim_styles.iter(), |v| {
        v.xref_dependent || !v.xref_handle.is_null()
    }) && same(a.views.iter(), b.views.iter(), |v| {
        v.xref_dependent || !v.xref_handle.is_null()
    }) && same(a.vports.iter(), b.vports.iter(), |v| {
        v.xref_dependent || !v.xref_handle.is_null()
    }) && same(a.ucss.iter(), b.ucss.iter(), |v| {
        v.xref_dependent || !v.xref_handle.is_null()
    }) && same(a.vx_table.iter(), b.vx_table.iter(), |v| {
        v.is_xref_dependent || !v.xref_handle.is_null()
    }) && same(a.app_ids.iter(), b.app_ids.iter(), |_| false)
}

fn protected_entities_match(a: &CadDocument, b: &CadDocument) -> Result<bool, CadError> {
    let model = a
        .block_records
        .get("*Model_Space")
        .ok_or_else(|| refuse("model space"))?;
    for block in a.block_records.iter() {
        if block.flags.is_external || (is_xref_block(block) && !block.entity_handles.is_empty()) {
            return Err(refuse(
                "direct external references without embedded contents",
            ));
        }
    }
    for entity in a.entities() {
        let c = entity.common();
        let attachment = cad_kernel::as_insert(entity)
            .and_then(|ins| cad_kernel::resolve_insert_block(a, ins))
            .is_some_and(is_xref_block);
        if attachment && (c.owner_handle != model.handle || c.xdictionary_handle.is_some()) {
            return Err(refuse(
                "direct model placements without extension dictionaries",
            ));
        }
        let style = match entity {
            EntityType::Text(text) => Some(text.style.as_str()),
            EntityType::MText(text) => Some(text.style.as_str()),
            EntityType::Dimension(dim) => Some(dim.base().style_name.as_str()),
            _ => None,
        };
        let dependent = style.is_some_and(|s| s.contains('|'))
            || c.layer.contains('|')
            || c.linetype.contains('|')
            || a.layers
                .get(&c.layer)
                .is_some_and(|l| l.flags.xref_dependent || !l.xref_block_record_handle.is_null());
        if (attachment || dependent) && b.get_entity(c.handle) != Some(entity) {
            return Ok(false);
        }
    }
    Ok(true)
}
