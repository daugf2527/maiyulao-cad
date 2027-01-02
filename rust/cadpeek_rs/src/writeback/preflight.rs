use acadrust::objects::ObjectType;
use acadrust::xdata::{ExtendedData, ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DwgWriter, DxfVersion, DxfWriter, EntityType, Handle};
use std::collections::HashSet;
use std::path::Path;

/// Returns true if the document contains any non-ASCII strings in text/annotation entities
/// or symbol table names that cannot be encoded losslessly into legacy (< AC1021) files
/// without a version upgrade to UTF-8/UTF-16LE.
pub(crate) fn doc_has_non_ascii_text(doc: &CadDocument) -> bool {
    if doc.layers.iter().any(|l| !l.name.is_ascii())
        || doc.block_records.iter().any(|b| !b.name.is_ascii())
        || doc.text_styles.iter().any(|s| !s.name.is_ascii())
        || doc.dim_styles.iter().any(|s| !s.name.is_ascii())
    {
        return true;
    }
    for e in doc.entities() {
        let c = e.common();
        if !c.layer.is_ascii() || !c.linetype.is_ascii() {
            return true;
        }
        if let Some(ins) = cad_kernel::as_insert(e) {
            if !ins.block_name.is_ascii() {
                return true;
            }
            for attr in &ins.attributes {
                if !attr.tag.is_ascii()
                    || !attr.value.is_ascii()
                    || attr
                        .embedded_mtext
                        .as_deref()
                        .is_some_and(|m| !m.value.is_ascii())
                {
                    return true;
                }
            }
            continue;
        }
        let entity_non_ascii = match e {
            EntityType::Text(t) => !t.value.is_ascii() || !t.style.is_ascii(),
            EntityType::MText(m) => !m.value.is_ascii() || !m.style.is_ascii(),
            EntityType::Dimension(d) => {
                !d.base().text.is_ascii() || !d.base().style_name.is_ascii()
            }
            EntityType::MultiLeader(ml) => ml.text().is_some_and(|s| !s.is_ascii()),
            EntityType::AttributeEntity(a) => {
                !a.tag.is_ascii()
                    || !a.value.is_ascii()
                    || a.embedded_mtext
                        .as_deref()
                        .is_some_and(|m| !m.value.is_ascii())
            }
            EntityType::AttributeDefinition(a) => {
                !a.tag.is_ascii()
                    || !a.default_value.is_ascii()
                    || !a.prompt.is_ascii()
                    || a.embedded_mtext
                        .as_deref()
                        .is_some_and(|m| !m.value.is_ascii())
            }
            EntityType::Table(tb) => (0..tb.row_count()).any(|r| {
                (0..tb.column_count())
                    .any(|c| tb.cell_text(r, c).is_some_and(|s| !s.is_ascii()))
            }),
            _ => false,
        };
        if entity_non_ascii {
            return true;
        }
    }
    false
}

fn doc_has_unencodable_legacy_text(doc: &CadDocument) -> bool {
    let cp_idx = acadrust::io::dxf::code_page::dwg_code_page_index(&doc.header.code_page);
    let encoding = acadrust::io::dxf::code_page::encoding_from_dwg_code_page(cp_idx);
    let has_unencodable = |s: &str| !s.is_ascii() && s.chars().any(|ch| !encoding.can_encode(ch));
    if doc.layers.iter().any(|l| has_unencodable(&l.name))
        || doc.block_records.iter().any(|b| has_unencodable(&b.name))
        || doc.text_styles.iter().any(|s| has_unencodable(&s.name))
        || doc.dim_styles.iter().any(|s| has_unencodable(&s.name))
    {
        return true;
    }
    for e in doc.entities() {
        let c = e.common();
        if has_unencodable(&c.layer) || has_unencodable(&c.linetype) {
            return true;
        }
        if let Some(ins) = cad_kernel::as_insert(e) {
            if has_unencodable(&ins.block_name) {
                return true;
            }
            for attr in &ins.attributes {
                if has_unencodable(&attr.tag)
                    || has_unencodable(&attr.value)
                    || attr
                        .embedded_mtext
                        .as_deref()
                        .is_some_and(|m| has_unencodable(&m.value))
                {
                    return true;
                }
            }
            continue;
        }
        let bad = match e {
            EntityType::Text(t) => has_unencodable(&t.value) || has_unencodable(&t.style),
            EntityType::MText(m) => has_unencodable(&m.value) || has_unencodable(&m.style),
            EntityType::Dimension(d) => {
                has_unencodable(&d.base().text) || has_unencodable(&d.base().style_name)
            }
            EntityType::MultiLeader(ml) => ml.text().is_some_and(has_unencodable),
            EntityType::AttributeEntity(a) => {
                has_unencodable(&a.tag)
                    || has_unencodable(&a.value)
                    || a.embedded_mtext
                        .as_deref()
                        .is_some_and(|m| has_unencodable(&m.value))
            }
            EntityType::AttributeDefinition(a) => {
                has_unencodable(&a.tag)
                    || has_unencodable(&a.default_value)
                    || has_unencodable(&a.prompt)
                    || a.embedded_mtext
                        .as_deref()
                        .is_some_and(|m| has_unencodable(&m.value))
            }
            EntityType::Table(tb) => (0..tb.row_count()).any(|r| {
                (0..tb.column_count())
                    .any(|c| tb.cell_text(r, c).is_some_and(has_unencodable))
            }),
            _ => false,
        };
        if bad {
            return true;
        }
    }
    false
}

fn find_r12_dangling_dim_blocks(doc: &CadDocument) -> Vec<Handle> {
    doc.entities()
        .filter_map(|e| {
            let EntityType::Dimension(d) = e else {
                return None;
            };
            let name = d.base().block_name.as_str();
            (!name.is_empty() && doc.block_records.get(name).is_none())
                .then_some(d.base().common.handle)
        })
        .collect()
}

fn find_r12_dangling_insert_blocks(doc: &CadDocument) -> Vec<Handle> {
    doc.entities()
        .filter_map(|e| {
            let ins = cad_kernel::as_insert(e)?;
            let name = ins.block_name.as_str();
            (!name.is_empty() && doc.block_records.get(name).is_none())
                .then_some(ins.common.handle)
        })
        .collect()
}

/// Mirror `acadrust::io::dwg::r12::needs_r12_downsave` so preflight catches R12
/// DWG down-saves before `R12Writer` drops `BLOCK_RECORD` entries (e.g. `*X1`).
pub(crate) fn r12_needs_downsave(doc: &CadDocument) -> bool {
    doc.entities().any(|entity| {
        !matches!(
            entity,
            EntityType::Point(_)
                | EntityType::Line(_)
                | EntityType::Circle(_)
                | EntityType::Arc(_)
                | EntityType::Text(_)
                | EntityType::Solid(_)
                | EntityType::Face3D(_)
                | EntityType::Block(_)
                | EntityType::BlockEnd(_)
                | EntityType::Viewport(_)
                | EntityType::AttributeDefinition(_)
                | EntityType::AttributeEntity(_)
                | EntityType::Dimension(_)
                | EntityType::Polyline(_)
                | EntityType::Polyline2D(_)
                | EntityType::Polyline3D(_)
                | EntityType::PolyfaceMesh(_)
                | EntityType::PolygonMesh(_)
                | EntityType::Shape(_)
                | EntityType::Seqend(_)
        ) && cad_kernel::as_insert(entity).is_none()
    })
}

pub(crate) fn check_encoding(doc: &CadDocument, dwg: bool) -> Result<(), crate::CadError> {
    if doc.version == DxfVersion::Unknown {
        return Err(crate::CadError::lossy_write_refused(
            "unknown CAD version requires version upgrade",
        ));
    }
    // Legacy DXF (< AC1021) cannot encode arbitrary UTF-8 strings without a version upgrade
    // to AC1027, and R12 (AC1009) DWG lacks R13+ CIF escape decoding. Native R13..R2004
    // (AC1012..AC1018) DWG encodes strings via DWGCODEPAGE + CIF escapes and relies on
    // post-write `writeback_differences` readback conservation for exact fidelity.
    if (!dwg && doc.version < DxfVersion::AC1021 && doc_has_non_ascii_text(doc))
        || (dwg && doc.version == DxfVersion::AC1009 && doc_has_unencodable_legacy_text(doc))
    {
        return Err(crate::CadError::lossy_write_refused(format!(
            "non-ASCII text cannot be losslessly encoded in legacy {:?} without version upgrade",
            doc.version
        )));
    }
    let loss = if dwg {
        let (entities, objects) = inspect_dwg_write_losses(doc, doc.version);
        let r12_dangling = doc.version == DxfVersion::AC1009
            && (!find_r12_dangling_dim_blocks(doc).is_empty()
                || !find_r12_dangling_insert_blocks(doc).is_empty()
                || r12_needs_downsave(doc));
        r12_dangling
            || !entities.is_empty()
            || !objects.is_empty()
            || !DwgWriter::write_diagnostics(doc).is_empty()
    } else {
        let writer = DxfWriter::new(doc);
        !writer.omitted_aec_records().is_empty()
            || !writer.proxy_format_substitutions().is_empty()
    };
    if loss {
        return Err(crate::CadError::lossy_write_refused(
            "writer would omit or substitute source records",
        ));
    }
    Ok(())
}

/// Non-destructively inspect which entities/objects in `doc` cannot be encoded cleanly
/// by `acadrust::DwgWriter` at `target_ver` without being stripped.
pub(crate) fn inspect_dwg_write_losses(
    doc: &CadDocument,
    target_ver: DxfVersion,
) -> (Vec<(Handle, String)>, Vec<(Handle, String)>) {
    use acadrust::entities::ExtendedEntityData;
    use acadrust::objects::{BlockPropertiesTableValue, DynamicBlockData};

    let ver = target_ver;
    let mut bad_entities: Vec<(Handle, String)> = Vec::new();
    for e in doc.entities() {
        let h = e.common().handle;
        let bad_reason: Option<String> = match e {
            EntityType::Unknown(u) => {
                if u.raw_dwg_data.is_none()
                    || u.dwg_source_version.is_some_and(|v| v != ver)
                    || ver == DxfVersion::AC1009
                {
                    Some(format!(
                        "custom entity {} (handle {:X})",
                        u.dxf_name,
                        h.value()
                    ))
                } else {
                    None
                }
            }
            EntityType::Extended(ext) => match &ext.data {
                other if other.toolset_record().is_some() => {
                    if let Some((ts, d)) = other.toolset_record() {
                        if d.raw_dwg_data.is_none()
                            || d.dwg_source_version.is_some_and(|v| v != ver)
                            || ver == DxfVersion::AC1009
                        {
                            Some(format!(
                                "{ts:?} entity {} (handle {:X})",
                                d.dxf_name,
                                h.value()
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                ExtendedEntityData::Format(d) => {
                    if d.raw_dwg_data.is_none()
                        || d.raw_dwg_version.is_some_and(|v| v != ver)
                        || ver == DxfVersion::AC1009
                    {
                        Some(format!("SPDS format entity (handle {:X})", h.value()))
                    } else {
                        None
                    }
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(r) = bad_reason {
            bad_entities.push((h, r));
        }
    }

    let mut bad_objects: Vec<(Handle, String)> = Vec::new();
    for (h, obj) in crate::iter_object_entries_deterministic(doc) {
        let bad_reason: Option<String> = match obj {
            ObjectType::Unknown {
                type_name,
                raw_dwg_data,
                raw_dwg_version,
                ..
            } => {
                if raw_dwg_data.is_none()
                    || raw_dwg_version.is_some_and(|v| v != ver)
                    || ver == DxfVersion::AC1009
                {
                    Some(format!(
                        "custom object {} (handle {:X})",
                        type_name,
                        h.value()
                    ))
                } else {
                    None
                }
            }
            other if other.toolset_record().is_some() => {
                if let Some((ts, a)) = other.toolset_record() {
                    if a.raw_dwg_data.is_none()
                        || a.raw_dwg_version.is_some_and(|v| v != ver)
                        || ver == DxfVersion::AC1009
                    {
                        Some(format!(
                            "{ts:?} object {} (handle {:X})",
                            a.dxf_name,
                            h.value()
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            ObjectType::DynamicBlock(val) => {
                if let DynamicBlockData::PropertiesTable(tbl) = &val.data {
                    let supported = tbl.fields.iter().all(|field| {
                        matches!(
                            (field.code, &field.value),
                            (90..=99, BlockPropertiesTableValue::Integer(_))
                                | (170..=179, BlockPropertiesTableValue::Integer(_))
                                | (290..=299, BlockPropertiesTableValue::Boolean(_))
                                | (140..=149, BlockPropertiesTableValue::Real(_))
                                | (300..=309, BlockPropertiesTableValue::Text(_))
                                | (340..=349, BlockPropertiesTableValue::Handle(_))
                        )
                    });
                    if !supported {
                        Some(format!(
                            "DynamicBlock PropertiesTable (handle {:X})",
                            h.value()
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(r) = bad_reason {
            bad_objects.push((h, r));
        }
    }
    (bad_entities, bad_objects)
}

fn xdata_references_any(xdata: &ExtendedData, doomed: &HashSet<Handle>) -> bool {
    xdata.records().iter().any(|rec| {
        rec.values
            .iter()
            .any(|v| matches!(v, XDataValue::Handle(h) if doomed.contains(h)))
    })
}

/// Zero out any XDATA group-1005 handles pointing into `doomed` (preserving positional layout
/// of surrounding XDATA values, matching DXF/DWG positional semantics) and invalidate cached
/// raw DWG EED blobs so the cleaned handles are re-encoded.
fn scrub_xdata_handles(xdata: &mut ExtendedData, doomed: &HashSet<Handle>) -> bool {
    if !xdata_references_any(xdata, doomed) {
        return false;
    }
    let updated: Vec<ExtendedDataRecord> = xdata
        .records()
        .iter()
        .map(|rec| {
            let mut next = ExtendedDataRecord::new(&rec.application_name);
            for v in &rec.values {
                match v {
                    XDataValue::Handle(h) if doomed.contains(h) => {
                        next.add_value(XDataValue::Handle(Handle::NULL));
                    }
                    other => next.add_value(other.clone()),
                }
            }
            next
        })
        .collect();
    xdata.clear();
    xdata.raw_dwg_eed.clear();
    for rec in updated {
        xdata.add_record(rec);
    }
    true
}

fn entity_references_any(e: &EntityType, doomed: &HashSet<Handle>) -> bool {
    let c = e.common();
    if c.reactors.iter().any(|h| doomed.contains(h))
        || c.xdictionary_handle.is_some_and(|h| doomed.contains(&h))
        || xdata_references_any(&c.extended_data, doomed)
    {
        return true;
    }
    if let Some(ins) = cad_kernel::as_insert(e) {
        if ins.attributes.iter().any(|attr| {
            attr.common.reactors.iter().any(|h| doomed.contains(h))
                || attr
                    .common
                    .xdictionary_handle
                    .is_some_and(|h| doomed.contains(&h))
                || xdata_references_any(&attr.common.extended_data, doomed)
        }) {
            return true;
        }
    }
    match e {
        EntityType::Hatch(h) => h
            .paths
            .iter()
            .any(|p| p.boundary_handles.iter().any(|bh| doomed.contains(bh))),
        EntityType::Leader(l) => doomed.contains(&l.annotation_handle),
        _ => false,
    }
}

/// Remove every reference to handles in `doomed` across block records, dictionaries,
/// draw-order tables (`SortEntitiesTable`), groups (`Group`), `XRecord`s, `Hatch` boundaries,
/// `Leader` annotations, entity `reactors` / `xdictionary_handle`, inline `Insert` attributes,
/// and XDATA 1005 handles (on both entities and objects).
///
/// Only entities that actually reference a doomed handle are touched via `get_entity_mut`,
/// preserving verbatim `raw_record` buffers on untouched entities.
pub(crate) fn purge_dangling_handles(doc: &mut CadDocument, doomed: &HashSet<Handle>) {
    if doomed.is_empty() {
        return;
    }

    for br in doc.block_records.iter_mut() {
        br.entity_handles.retain(|h| !doomed.contains(h));
    }

    for obj in doc.objects.values_mut() {
        match obj {
            ObjectType::Dictionary(dict) => {
                dict.entries
                    .retain(|(_, target_h)| !doomed.contains(target_h));
            }
            ObjectType::SortEntitiesTable(tbl) => {
                let mut changed = false;
                for &h in doomed {
                    if tbl.remove_entry(h).is_some() {
                        changed = true;
                    }
                }
                if changed {
                    tbl.raw_dxf_codes = None;
                    tbl.raw_dxf_version = None;
                }
            }
            ObjectType::Group(grp) => {
                grp.entities.retain(|h| !doomed.contains(h));
            }
            ObjectType::XRecord(xrec) => {
                let mut changed = false;
                let prev_entries = xrec.entries.len();
                xrec.entries
                    .retain(|entry| !entry.value.as_handle().is_some_and(|h| doomed.contains(&h)));
                if xrec.entries.len() != prev_entries {
                    changed = true;
                }
                let prev_refs = xrec.object_references.len();
                xrec.object_references
                    .retain(|r| !doomed.contains(&r.handle));
                if xrec.object_references.len() != prev_refs {
                    changed = true;
                }
                let prev_reactors = xrec.reactors.len();
                xrec.reactors.retain(|h| !doomed.contains(h));
                if xrec.reactors.len() != prev_reactors {
                    changed = true;
                }
                if xrec
                    .xdictionary_handle
                    .is_some_and(|h| doomed.contains(&h))
                {
                    xrec.xdictionary_handle = None;
                    changed = true;
                }
                if changed {
                    xrec.raw_dwg_data = None;
                    xrec.raw_dwg_version = None;
                    xrec.raw_data.clear();
                    xrec.preserve_object_reference_stream = false;
                }
            }
            _ => {}
        }
    }

    doc.object_xdata.retain(|h, _| !doomed.contains(h));
    for xdata in doc.object_xdata.values_mut() {
        scrub_xdata_handles(xdata, doomed);
    }

    let dirty_entities: Vec<Handle> = doc
        .entities()
        .filter(|e| entity_references_any(e, doomed))
        .map(|e| e.common().handle)
        .collect();

    for eh in dirty_entities {
        let Some(entity) = doc.get_entity_mut(eh) else {
            continue;
        };
        match entity {
            EntityType::Hatch(h) => {
                let mut removed_any = false;
                for p in &mut h.paths {
                    let before = p.boundary_handles.len();
                    p.boundary_handles.retain(|bh| !doomed.contains(bh));
                    if p.boundary_handles.len() != before {
                        removed_any = true;
                    }
                }
                if removed_any && h.paths.iter().all(|p| p.boundary_handles.is_empty()) {
                    h.is_associative = false;
                }
            }
            EntityType::Leader(l) => {
                if doomed.contains(&l.annotation_handle) {
                    l.annotation_handle = Handle::NULL;
                }
            }
            _ => {}
        }
        if let Some(ins) = crate::expander::as_insert_mut(entity) {
            for attr in &mut ins.attributes {
                attr.common.reactors.retain(|h| !doomed.contains(h));
                if attr
                    .common
                    .xdictionary_handle
                    .is_some_and(|h| doomed.contains(&h))
                {
                    attr.common.xdictionary_handle = None;
                }
                scrub_xdata_handles(&mut attr.common.extended_data, doomed);
            }
        }
        let c = entity.common_mut();
        c.reactors.retain(|h| !doomed.contains(h));
        if c.xdictionary_handle.is_some_and(|h| doomed.contains(&h)) {
            c.xdictionary_handle = None;
        }
        scrub_xdata_handles(&mut c.extended_data, doomed);
    }
}

/// Strip custom/architecture/unknown entities and objects that `acadrust::DwgWriter`
/// cannot encode for `doc.version` (e.g., `DATATABLE`, plugin dictionaries, or raw records
/// from an older DWG version after upgrading to `AC1027`), and purge all dangling handle
/// references from `BlockRecord`, `Dictionary`, `SortEntitiesTable`, `Group`, `XRecord`,
/// `Hatch` boundaries, `Leader` annotations, entity `reactors`, and XDATA 1005 handles.
pub fn sanitize_doc_for_dwg_write(doc: &mut CadDocument) -> (usize, Vec<String>) {
    let ver = doc.version;
    let (bad_entities, bad_objects) = inspect_dwg_write_losses(doc, ver);

    let mut warnings: Vec<String> = Vec::new();
    let total_omitted = bad_entities.len() + bad_objects.len();
    let mut doomed_all: HashSet<Handle> = HashSet::with_capacity(total_omitted);

    for (h, reason) in &bad_entities {
        doc.remove_entity(*h);
        doomed_all.insert(*h);
        if warnings.len() < 20 {
            warnings.push(format!("Omitted non-encodable {reason} for DWG {ver:?}"));
        }
    }

    for (h, reason) in &bad_objects {
        doc.objects.remove(h);
        doomed_all.insert(*h);
        if warnings.len() < 20 {
            warnings.push(format!("Omitted non-encodable {reason} for DWG {ver:?}"));
        }
    }

    if !doomed_all.is_empty() {
        purge_dangling_handles(doc, &doomed_all);
    }

    if total_omitted > 20 {
        warnings.push(format!(
            "... and {} more omitted custom/unknown record(s) for DWG {ver:?}",
            total_omitted - 20
        ));
    }
    (total_omitted, warnings)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PreflightOptions {
    pub is_dwg_out: bool,
    pub has_non_ascii_additions: bool,
    pub allow_lossy_dwg: bool,
    pub strict_lossless: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PreflightOutcome {
    pub omitted_arch_records: usize,
    pub omitted_entities_count: usize,
    pub write_warnings: Vec<String>,
}

fn format_dwg_lossy_refusal(
    out_p: &Path,
    loss_reasons: &[String],
    dxf_omitted: usize,
    dxf_proxy_subs: usize,
) -> String {
    if dxf_omitted == 0 && dxf_proxy_subs == 0 {
        format!(
            "writing '{}' as .dwg would be lossy ({}). Write to a .dxf output path instead (recommended) or pass --allow-lossy (or --allow-lossy-dwg) to explicitly opt into degraded DWG output.",
            out_p.display(),
            loss_reasons.join(", ")
        )
    } else {
        let mut dxf_losses = Vec::new();
        if dxf_omitted > 0 {
            dxf_losses.push(format!("dxf_omitted_custom_records({dxf_omitted})"));
        }
        if dxf_proxy_subs > 0 {
            dxf_losses.push(format!("dxf_proxy_format_substitutions({dxf_proxy_subs})"));
        }
        format!(
            "writing '{}' as .dwg would be lossy ({}), and .dxf would also lose unsupported custom/proxy records ({}). Pass --allow-lossy (or --allow-lossy-dwg) to explicitly opt into degraded output, or keep the source drawing read-only and export visual/JSON review overlays.",
            out_p.display(),
            loss_reasons.join(", "),
            dxf_losses.join(", ")
        )
    }
}

fn preflight_dwg_write(
    doc: &mut CadDocument,
    out_p: &Path,
    opts: PreflightOptions,
    degraded_reasons: &mut Vec<String>,
) -> Result<(usize, usize, Vec<String>), crate::CadError> {
    let orig_version = doc.version;
    let r12_downsave_upgrade = orig_version == DxfVersion::AC1009 && r12_needs_downsave(doc);
    let needs_version_upgrade = orig_version == DxfVersion::Unknown
        || (orig_version < DxfVersion::AC1021 && opts.has_non_ascii_additions)
        || r12_downsave_upgrade;
    let target_ver = if needs_version_upgrade {
        DxfVersion::AC1027
    } else {
        orig_version
    };
    let (bad_ents, bad_objs) = inspect_dwg_write_losses(doc, target_ver);
    let (r12_dangling_dims, r12_dangling_inserts) = if target_ver == DxfVersion::AC1009 {
        (find_r12_dangling_dim_blocks(doc), find_r12_dangling_insert_blocks(doc))
    } else {
        (Vec::new(), Vec::new())
    };
    let bad_ent_cnt = bad_ents.len();
    let would_omit = bad_ent_cnt + bad_objs.len();
    let mut loss_reasons: Vec<String> = Vec::new();
    if needs_version_upgrade {
        loss_reasons.push(format!(
            "dwg_version_upgrade({orig_version:?}->{target_ver:?})"
        ));
    }
    if would_omit > 0 {
        loss_reasons.push(format!("dwg_omitted_custom_records({would_omit})"));
    }
    if !r12_dangling_dims.is_empty() {
        loss_reasons.push(format!(
            "dwg_r12_dangling_dim_blocks({})",
            r12_dangling_dims.len()
        ));
    }
    if !r12_dangling_inserts.is_empty() {
        loss_reasons.push(format!(
            "dwg_r12_dangling_insert_blocks({})",
            r12_dangling_inserts.len()
        ));
    }
    if !loss_reasons.is_empty() && (!opts.allow_lossy_dwg || opts.strict_lossless) {
        let dxf_probe = DxfWriter::new(doc);
        let dxf_omitted = dxf_probe.omitted_aec_records().len();
        let dxf_proxy_subs = dxf_probe.proxy_format_substitutions().len();
        let detail =
            format_dwg_lossy_refusal(out_p, &loss_reasons, dxf_omitted, dxf_proxy_subs);
        return Err(if opts.strict_lossless {
            crate::CadError::lossy_write_refused(detail)
        } else {
            crate::CadError::lossy_dwg_write_refused(detail)
        });
    }
    if needs_version_upgrade {
        doc.version = target_ver;
    }
    let (omitted_cnt, mut warnings) = if would_omit > 0 {
        sanitize_doc_for_dwg_write(doc)
    } else {
        (0, Vec::new())
    };
    for h in &r12_dangling_dims {
        if let Some(EntityType::Dimension(d)) = doc.get_entity_mut(*h) {
            let old = std::mem::take(&mut d.base_mut().block_name);
            if warnings.len() < 20 {
                warnings.push(format!(
                    "Cleared dangling R12 Dimension block_name '{old}' (handle {:X})",
                    h.value()
                ));
            }
        }
    }
    if !r12_dangling_inserts.is_empty() {
        for h in &r12_dangling_inserts {
            if let Some(ins) = doc.get_entity(*h).and_then(cad_kernel::as_insert) {
                if warnings.len() < 20 {
                    warnings.push(format!(
                        "Omitted dangling R12 Insert referencing missing block '{}' (handle {:X})",
                        ins.block_name,
                        h.value()
                    ));
                }
            }
        }
        let purge: HashSet<Handle> = r12_dangling_inserts.iter().copied().collect();
        purge_dangling_handles(doc, &purge);
    }
    if !loss_reasons.is_empty() {
        degraded_reasons.extend(loss_reasons);
    }
    Ok((omitted_cnt, bad_ent_cnt, warnings))
}

fn preflight_dxf_write(
    doc: &mut CadDocument,
    out_p: &Path,
    opts: PreflightOptions,
    degraded_reasons: &mut Vec<String>,
) -> Result<(usize, usize, Vec<String>), crate::CadError> {
    let orig_version = doc.version;
    let needs_version_upgrade = doc.version == DxfVersion::Unknown
        || (doc.version < DxfVersion::AC1021 && opts.has_non_ascii_additions);
    if needs_version_upgrade {
        if opts.strict_lossless {
            return Err(crate::CadError::lossy_write_refused(format!(
                "writing '{}' as .dxf would require version upgrade ({orig_version:?}->AC1027) for non-ASCII annotations.",
                out_p.display()
            )));
        }
        doc.version = DxfVersion::AC1027;
    }
    let writer = DxfWriter::new(doc);
    let omissions = writer.omitted_aec_records();
    let proxy_subs = writer.proxy_format_substitutions();
    let omitted_count = omissions.len();
    if (omitted_count > 0 || !proxy_subs.is_empty())
        && (opts.strict_lossless || !opts.allow_lossy_dwg)
    {
        let mut loss_reasons = Vec::new();
        if omitted_count > 0 {
            loss_reasons.push(format!("dxf_omitted_custom_records({omitted_count})"));
        }
        if !proxy_subs.is_empty() {
            loss_reasons.push(format!(
                "dxf_proxy_format_substitutions({})",
                proxy_subs.len()
            ));
        }
        let sample: Vec<String> = omissions
            .iter()
            .chain(proxy_subs.iter())
            .take(3)
            .map(|om| format!("{}({})", om.name, om.handle))
            .collect();
        let sample_suffix = if sample.is_empty() {
            String::new()
        } else {
            format!(" [e.g. {}]", sample.join(", "))
        };
        let guidance = if opts.strict_lossless {
            ""
        } else {
            " Pass --allow-lossy (or --allow-lossy-dwg) to explicitly opt into degraded DXF output, or keep the source drawing read-only and export review overlays."
        };
        return Err(crate::CadError::lossy_write_refused(format!(
            "writing '{}' as .dxf would lose unsupported custom/proxy records ({}){}.{}",
            out_p.display(),
            loss_reasons.join(", "),
            sample_suffix,
            guidance
        )));
    }
    let mut warnings: Vec<String> = omissions
        .iter()
        .take(20)
        .map(|om| format!("Omitted {} (handle {}): {}", om.name, om.handle, om.reason))
        .collect();
    if omitted_count > 20 {
        warnings.push(format!(
            "... and {} more omitted architecture/custom record(s)",
            omitted_count - 20
        ));
    }
    if !proxy_subs.is_empty() {
        degraded_reasons.push(format!(
            "dxf_proxy_format_substitutions({})",
            proxy_subs.len()
        ));
        warnings.extend(proxy_subs.iter().take(20).map(|om| {
            format!(
                "Substituted {} (handle {}): {}",
                om.name, om.handle, om.reason
            )
        }));
    }
    let omitted_entities = omissions
        .iter()
        .filter(|om| doc.get_entity(om.handle).is_some())
        .count();
    Ok((omitted_count, omitted_entities, warnings))
}

/// Centralized pre-write flight check shared by native CAD writers.
/// Handles legacy version upgrade detection, DWG non-encodable record sanitization,
/// `DwgWriter::write_diagnostics`, `DxfWriter::omitted_aec_records` /
/// `proxy_format_substitutions`, and unified `--strict-lossless` / `--allow-lossy` refusal.
pub(crate) fn prepare_document_for_write(
    doc: &mut CadDocument,
    out_p: &Path,
    opts: PreflightOptions,
    degraded_reasons: &mut Vec<String>,
) -> Result<PreflightOutcome, crate::CadError> {
    let orig_version = doc.version;
    let (omitted_arch_records, omitted_entities_count, mut write_warnings) = if opts.is_dwg_out {
        preflight_dwg_write(doc, out_p, opts, degraded_reasons)?
    } else {
        preflight_dxf_write(doc, out_p, opts, degraded_reasons)?
    };

    if !opts.is_dwg_out && doc.version != orig_version {
        let reason = format!("dxf_version_upgrade({orig_version:?}->{:?})", doc.version);
        degraded_reasons.push(reason.clone());
        write_warnings.push(reason);
    }
    if !opts.is_dwg_out && omitted_arch_records > 0 {
        degraded_reasons.push(format!(
            "dxf_omitted_custom_records({omitted_arch_records})"
        ));
    }
    if opts.is_dwg_out {
        let diagnostics = DwgWriter::write_diagnostics(doc);
        if !diagnostics.is_empty() {
            degraded_reasons.push(format!("dwg_write_diagnostics({})", diagnostics.len()));
            write_warnings.extend(
                diagnostics
                    .iter()
                    .take(20)
                    .map(|d| format!("{} ({}, {})", d.code, d.table, d.handle)),
            );
        }
    }
    if opts.strict_lossless && !degraded_reasons.is_empty() {
        return Err(crate::CadError::lossy_write_refused(format!(
            "refusing to publish '{}' under --strict-lossless ({}).",
            out_p.display(),
            degraded_reasons.join("; ")
        )));
    }
    Ok(PreflightOutcome {
        omitted_arch_records,
        omitted_entities_count,
        write_warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::classes::ToolsetObject;
    use std::path::Path;

    fn doc_with_unsupported_arch_object() -> CadDocument {
        let mut doc = CadDocument::with_version(DxfVersion::AC1027);
        let arch = ToolsetObject::new("AEC_WALL_STYLE", Handle::new(0x900), Handle::new(0x0C));
        doc.objects.insert(arch.handle, ObjectType::Arch(arch));
        doc
    }

    #[test]
    fn preflight_default_dxf_refuses_omitted_custom_records_and_allows_explicit_opt_in() {
        let mut doc = doc_with_unsupported_arch_object();
        let mut degraded = Vec::new();
        let err = prepare_document_for_write(
            &mut doc,
            Path::new("out.dxf"),
            PreflightOptions {
                is_dwg_out: false,
                has_non_ascii_additions: false,
                allow_lossy_dwg: false,
                strict_lossless: false,
            },
            &mut degraded,
        )
        .expect_err("default DXF write must refuse silent omission of custom/proxy records");
        let msg = err.to_string();
        assert!(matches!(err, crate::CadError::LossyWriteRefused(_)), "{msg}");
        assert!(msg.contains("dxf_omitted_custom_records(1)"), "{msg}");
        assert!(msg.contains("--allow-lossy"), "{msg}");

        // Explicit opt-in succeeds and reports exact loss details.
        let mut degraded_opt = Vec::new();
        let outcome = prepare_document_for_write(
            &mut doc,
            Path::new("out.dxf"),
            PreflightOptions {
                is_dwg_out: false,
                has_non_ascii_additions: false,
                allow_lossy_dwg: true,
                strict_lossless: false,
            },
            &mut degraded_opt,
        )
        .expect("explicit --allow-lossy opt-in must permit degraded DXF output");
        assert_eq!(outcome.omitted_arch_records, 1);
        assert!(degraded_opt
            .iter()
            .any(|r| r == "dxf_omitted_custom_records(1)"));
        assert!(outcome
            .write_warnings
            .iter()
            .any(|w| w.contains("AEC_WALL_STYLE")));

        // strict_lossless always refuses even if allow_lossy_dwg is true.
        let mut degraded_strict = Vec::new();
        let strict_err = prepare_document_for_write(
            &mut doc,
            Path::new("out.dxf"),
            PreflightOptions {
                is_dwg_out: false,
                has_non_ascii_additions: false,
                allow_lossy_dwg: true,
                strict_lossless: true,
            },
            &mut degraded_strict,
        )
        .expect_err("strict_lossless must refuse DXF omissions");
        assert!(matches!(strict_err, crate::CadError::LossyWriteRefused(_)));
    }

    #[test]
    fn preflight_dwg_refusal_does_not_recommend_dxf_when_dxf_also_loses_records() {
        let mut doc = doc_with_unsupported_arch_object();
        let mut degraded = Vec::new();
        let err = prepare_document_for_write(
            &mut doc,
            Path::new("out.dwg"),
            PreflightOptions {
                is_dwg_out: true,
                has_non_ascii_additions: false,
                allow_lossy_dwg: false,
                strict_lossless: false,
            },
            &mut degraded,
        )
        .expect_err("default DWG write must refuse unsupported arch records");
        let msg = err.to_string();
        assert!(
            matches!(err, crate::CadError::LossyDwgWriteRefused(_)),
            "{msg}"
        );
        assert!(
            !msg.contains("Write to a .dxf output path instead"),
            "must not mislead user to save as DXF when DXF also drops records: {msg}"
        );
        assert!(msg.contains("dxf_omitted_custom_records(1)"), "{msg}");
    }

    #[test]
    fn preflight_dwg_refusal_still_recommends_dxf_when_dxf_is_lossless() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1018);
        let mut degraded = Vec::new();
        let err = prepare_document_for_write(
            &mut doc,
            Path::new("out.dwg"),
            PreflightOptions {
                is_dwg_out: true,
                has_non_ascii_additions: true,
                allow_lossy_dwg: false,
                strict_lossless: false,
            },
            &mut degraded,
        )
        .expect_err("AC1018 DWG with non-ASCII additions requires version upgrade");
        let msg = err.to_string();
        assert!(
            msg.contains("Write to a .dxf output path instead (recommended)"),
            "clean DXF path should remain recommended: {msg}"
        );
    }

    #[test]
    fn preflight_r12_dangling_dimension_block_refused_strict_and_cleared_lossy() {
        use acadrust::entities::{Dimension, DimensionLinear};
        let mut doc = CadDocument::with_version(DxfVersion::AC1009);
        let mut dim = DimensionLinear::default();
        dim.base.common.handle = Handle::new(0x101);
        dim.base.block_name = "*D0".to_owned();
        let dim_h = doc
            .add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
            .unwrap();

        let mut degraded = Vec::new();
        let err = prepare_document_for_write(
            &mut doc,
            Path::new("out_r12.dwg"),
            PreflightOptions {
                is_dwg_out: true,
                has_non_ascii_additions: false,
                allow_lossy_dwg: false,
                strict_lossless: true,
            },
            &mut degraded,
        )
        .expect_err("strict R12 write must refuse dangling Dimension block_name");
        assert!(matches!(err, crate::CadError::LossyWriteRefused(_)), "{err}");
        assert!(err.to_string().contains("dwg_r12_dangling_dim_blocks(1)"), "{err}");

        let mut degraded_lossy = Vec::new();
        let outcome = prepare_document_for_write(
            &mut doc,
            Path::new("out_r12.dwg"),
            PreflightOptions {
                is_dwg_out: true,
                has_non_ascii_additions: false,
                allow_lossy_dwg: true,
                strict_lossless: false,
            },
            &mut degraded_lossy,
        )
        .expect("lossy R12 write must clear dangling Dimension block_name");
        assert!(degraded_lossy.iter().any(|r| r == "dwg_r12_dangling_dim_blocks(1)"));
        assert!(outcome.write_warnings.iter().any(|w| w.contains("*D0")));
        let EntityType::Dimension(cleared) = doc.get_entity(dim_h).unwrap() else {
            panic!("expected dimension");
        };
        assert!(cleared.base().block_name.is_empty());
    }

    #[test]
    fn preflight_r12_hatch_and_dangling_insert_blocks_refused_strict_and_handled_lossy() {
        use acadrust::entities::Insert;
        let mut doc = CadDocument::with_version(DxfVersion::AC1009);
        doc.add_entity(EntityType::Hatch(Box::new(acadrust::entities::Hatch::solid())))
            .unwrap();
        let mut degraded = Vec::new();
        let strict_err = prepare_document_for_write(
            &mut doc,
            Path::new("out_r12.dwg"),
            PreflightOptions {
                is_dwg_out: true,
                has_non_ascii_additions: false,
                allow_lossy_dwg: false,
                strict_lossless: true,
            },
            &mut degraded,
        )
        .expect_err("strict R12 write with HATCH must refuse cleanly instead of DwgWriter *X1 failure");
        assert!(matches!(strict_err, crate::CadError::LossyWriteRefused(_)), "{strict_err}");

        let mut degraded_lossy = Vec::new();
        prepare_document_for_write(
            &mut doc,
            Path::new("out_r12.dwg"),
            PreflightOptions {
                is_dwg_out: true,
                has_non_ascii_additions: false,
                allow_lossy_dwg: true,
                strict_lossless: false,
            },
            &mut degraded_lossy,
        )
        .expect("lossy R12 write with HATCH upgrades cleanly to AC1027");
        assert_eq!(doc.version, DxfVersion::AC1027);
        assert!(degraded_lossy.iter().any(|r| r == "dwg_version_upgrade(AC1009->AC1027)"));

        let mut ins_doc = CadDocument::with_version(DxfVersion::AC1009);
        ins_doc
            .add_entity(EntityType::Insert(Box::new(Insert::new("*X1", acadrust::Vector3::ZERO))))
            .unwrap();
        let ins_err = prepare_document_for_write(
            &mut ins_doc,
            Path::new("out_r12.dwg"),
            PreflightOptions {
                is_dwg_out: true,
                has_non_ascii_additions: false,
                allow_lossy_dwg: false,
                strict_lossless: true,
            },
            &mut Vec::new(),
        )
        .expect_err("strict R12 write must refuse dangling Insert *X1");
        assert!(ins_err.to_string().contains("dwg_r12_dangling_insert_blocks(1)"), "{ins_err}");
    }
}
