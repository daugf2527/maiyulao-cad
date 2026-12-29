use super::conservation;
use acadrust::{CadDocument, EntityType};

pub(super) fn collect_known_handles(doc: &CadDocument) -> std::collections::HashSet<acadrust::Handle> {
    let mut handles = std::collections::HashSet::new();
    for h in doc.objects.keys() {
        if !h.is_null() {
            handles.insert(*h);
        }
    }
    for br in doc.block_records.iter() {
        for h in [br.handle, br.block_entity_handle, br.block_end_handle] {
            if !h.is_null() {
                handles.insert(h);
            }
        }
        for &eh in &br.entity_handles {
            if !eh.is_null() {
                handles.insert(eh);
            }
        }
    }
    for e in doc.entities() {
        let h = e.common().handle;
        if !h.is_null() {
            handles.insert(h);
        }
        if let Some(ins) = cad_kernel::as_insert(e) {
            for attr in &ins.attributes {
                if !attr.common.handle.is_null() {
                    handles.insert(attr.common.handle);
                }
            }
            if let Some(sh) = ins.seqend_handle.filter(|h| !h.is_null()) {
                handles.insert(sh);
            }
        } else {
            match e {
                EntityType::Polyline2D(p) => {
                    for v in &p.vertices {
                        if !v.handle.is_null() {
                            handles.insert(v.handle);
                        }
                    }
                    if let Some(sh) = p.seqend_handle.filter(|h| !h.is_null()) {
                        handles.insert(sh);
                    }
                }
                EntityType::PolygonMesh(m) => {
                    handles.extend(m.vertices.iter().map(|v| v.common.handle)
                        .chain(m.seqend_handle).filter(|h| !h.is_null()));
                }
                EntityType::Polyline3D(p) => {
                    if let Some(sh) = p.seqend_handle.filter(|h| !h.is_null()) {
                        handles.insert(sh);
                    }
                    for v in &p.vertices {
                        if !v.handle.is_null() {
                            handles.insert(v.handle);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for r in doc.layers.iter() {
        handles.insert(r.handle);
    }
    for r in doc.line_types.iter() {
        handles.insert(r.handle);
    }
    for r in doc.text_styles.iter() {
        handles.insert(r.handle);
    }
    for r in doc.dim_styles.iter() {
        handles.insert(r.handle);
    }
    for r in doc.app_ids.iter() {
        handles.insert(r.handle);
    }
    for r in doc.views.iter() {
        handles.insert(r.handle);
    }
    for r in doc.vports.iter() {
        handles.insert(r.handle);
    }
    for r in doc.ucss.iter() {
        handles.insert(r.handle);
    }
    for th in [
        doc.layers.handle(),
        doc.line_types.handle(),
        doc.text_styles.handle(),
        doc.dim_styles.handle(),
        doc.app_ids.handle(),
        doc.views.handle(),
        doc.vports.handle(),
        doc.ucss.handle(),
        doc.block_records.handle(),
    ] {
        if !th.is_null() {
            handles.insert(th);
        }
    }
    handles.remove(&acadrust::Handle::NULL);
    handles
}

// Newer AutoCAD/acadrust DXF/DWG records drop the legacy `AcDbSavedByObjectVersion`
// ACAD XDATA pair at or above the record's version threshold (matching `mark_object_version`).
fn version_marker_threshold_for_object(
    obj: &acadrust::objects::ObjectType,
) -> Option<acadrust::DxfVersion> {
    use acadrust::{objects::ObjectType, DxfVersion};
    match obj {
        ObjectType::VisualStyle(_) => Some(DxfVersion::AC1024),
        ObjectType::DynamicBlock(node)
            if matches!(
                node.dxf_name.as_str(),
                "ACSH_EXTRUSION_CLASS" | "ACSH_SWEEP_CLASS"
            ) =>
        {
            Some(DxfVersion::AC1021)
        }
        _ => None,
    }
}

fn version_marker_threshold_for_entity(entity: &EntityType) -> Option<acadrust::DxfVersion> {
    use acadrust::{entities::SurfaceKind, DxfVersion};
    match entity {
        EntityType::Light(_) => Some(DxfVersion::AC1024),
        EntityType::Surface(surface)
            if matches!(surface.kind, SurfaceKind::Extruded | SurfaceKind::Swept) =>
        {
            Some(DxfVersion::AC1021)
        }
        _ => None,
    }
}

fn stripped_version_marker_xdata(
    saved_version: acadrust::DxfVersion,
    threshold: Option<acadrust::DxfVersion>,
    expected: &acadrust::xdata::ExtendedData,
    actual: &acadrust::xdata::ExtendedData,
) -> bool {
    use acadrust::xdata::XDataValue;
    let Some(min_ver) = threshold else {
        return false;
    };
    if saved_version < min_ver {
        return false;
    }
    let Some(acad) = expected.get_record("ACAD") else {
        return false;
    };
    let marker = XDataValue::String("AcDbSavedByObjectVersion".into());
    let Some(idx) = acad
        .values
        .windows(2)
        .position(|pair| pair[0] == marker && matches!(pair[1], XDataValue::Integer16(_)))
    else {
        return false;
    };
    let mut cleaned = expected.clone();
    let mut rec = acad.clone();
    rec.values.drain(idx..idx + 2);
    if rec.values.is_empty() {
        cleaned.remove_record("ACAD");
    } else {
        cleaned.upsert_record(rec);
    }
    cleaned.records() == actual.records()
}

fn entity_version_marker_stripped(
    saved: &EntityType,
    saved_version: acadrust::DxfVersion,
    expected: &acadrust::xdata::ExtendedData,
) -> bool {
    stripped_version_marker_xdata(
        saved_version,
        version_marker_threshold_for_entity(saved),
        expected,
        &saved.common().extended_data,
    )
}

// R2007 VISUALSTYLE uses a mandatory ACAD version pair. Only accept an
// insertion at the front, with the entire original payload still present.
fn legacy_style_xdata(
    source: &CadDocument,
    saved: &CadDocument,
    h: acadrust::Handle,
    expected: &acadrust::xdata::ExtendedData,
    actual: &acadrust::xdata::ExtendedData,
) -> bool {
    use acadrust::{objects::ObjectType, xdata::XDataValue, DxfVersion};
    if let Some(obj) = saved.objects.get(&h) {
        if stripped_version_marker_xdata(
            saved.version,
            version_marker_threshold_for_object(obj),
            expected,
            actual,
        ) {
            return true;
        }
    }
    if ![source, saved].iter().all(|doc| {
        doc.version == DxfVersion::AC1021
            && doc.dwg_source_version == Some(doc.version)
            && matches!(doc.objects.get(&h), Some(ObjectType::VisualStyle(v)) if v.handle == h)
    }) {
        return false;
    }
    let Some(acad) = expected.get_record("ACAD") else {
        return false;
    };
    let marker = XDataValue::String("AcDbSavedByObjectVersion".into());
    if acad.application_name != "ACAD" || acad.values.contains(&marker) {
        return false;
    }
    let mut encoded = acad.clone();
    encoded.values.splice(0..0, [marker, XDataValue::Integer16(0)]);
    let mut records = expected.clone();
    records.upsert_record(encoded);
    records.records() == actual.records()
}

fn classify_xdata_diff(
    owner_label: &str,
    expected: &acadrust::xdata::ExtendedData,
    actual: &acadrust::xdata::ExtendedData,
    known_handles: &std::collections::HashSet<acadrust::Handle>,
    dangling_zeroed: &mut Vec<String>,
    live_handle_lost: &mut Vec<String>,
    other_xdata: &mut usize,
) {
    use acadrust::xdata::XDataValue;
    for rec in expected.records() {
        let Some(saved) = actual.get_record(&rec.application_name) else {
            *other_xdata += 1;
            continue;
        };
        if saved == rec {
            continue;
        }
        // Layer `AcCmTransparency` raw 0 (default opaque) canonicalizes to `Transparency::OPAQUE`
        // (`0x020000FF`) on write while `Layer::transparency` itself is checked explicitly below.
        if rec
            .application_name
            .eq_ignore_ascii_case("AcCmTransparency")
            && rec.values.as_slice() == [XDataValue::Integer32(0)]
            && saved.values.as_slice()
                == [XDataValue::Integer32(
                    acadrust::types::Transparency::OPAQUE.to_dxf_value(),
                )]
        {
            continue;
        }
        if saved.values.len() != rec.values.len() {
            *other_xdata += 1;
            continue;
        }
        let mut only_zeroed_handles = true;
        let mut local_dangling: Vec<u64> = Vec::new();
        let mut local_live: Vec<u64> = Vec::new();
        for (a, b) in rec.values.iter().zip(&saved.values) {
            if a == b {
                continue;
            }
            match (a, b) {
                (XDataValue::Handle(h_exp), XDataValue::Handle(h_act))
                    if !h_exp.is_null() && h_act.is_null() =>
                {
                    if known_handles.contains(h_exp) {
                        local_live.push(h_exp.value());
                    } else {
                        local_dangling.push(h_exp.value());
                    }
                }
                _ => {
                    only_zeroed_handles = false;
                    break;
                }
            }
        }
        if only_zeroed_handles && (!local_dangling.is_empty() || !local_live.is_empty()) {
            for h in local_dangling {
                dangling_zeroed.push(format!("{owner_label} {} 0x{h:X}->0", rec.application_name));
            }
            for h in local_live {
                live_handle_lost.push(format!("{owner_label} {} 0x{h:X}->0", rec.application_name));
            }
        } else {
            *other_xdata += 1;
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct WritebackFidelityReport {
    pub issues: Vec<String>,
    /// Number of distinct entities in `expected` that were missing or lost properties,
    /// geometry, attributes, dimension style overrides, or XDATA on readback.
    pub lossy_entities_count: usize,
}

/// Compare the document after intentional changes with a fresh, uncached read.
/// Do not use entity counts alone: losing XDATA can leave counts unchanged.
pub(crate) fn writeback_differences(expected: &CadDocument, actual: &CadDocument) -> Vec<String> {
    writeback_fidelity_report(expected, actual).issues
}

// Compare the declared identity, not the decoder. GB2312 and ANSI_936
// share a decoder but designate distinct DWG code pages (31 and 39).
pub(super) fn verify_code_page(
    expected: &CadDocument,
    actual: &CadDocument,
) -> Result<(), crate::CadError> {
    let before = &expected.header.code_page;
    let after = &actual.header.code_page;
    if !before.eq_ignore_ascii_case(after) {
        return Err(crate::CadError::lossy_write_refused(format!(
            "code_page({before}->{after})"
        )));
    }
    Ok(())
}

/// Detailed readback fidelity report including both human-readable issue summaries and
/// the structured count of distinct entities that suffered loss on readback.
pub(crate) fn writeback_fidelity_report(
    expected: &CadDocument,
    actual: &CadDocument,
) -> WritebackFidelityReport {
    let mut issues = Vec::new();
    let ids = super::r12::Identities::new(expected, actual);
    let indexed = super::r12::native(expected, actual);
    let known_handles = collect_known_handles(expected);
    if expected.version != actual.version {
        issues.push(format!(
            "version({:?}->{:?})",
            expected.version, actual.version
        ));
    }
    if let Err(error) = verify_code_page(expected, actual) {
        issues.push(error.to_string());
    }
    if expected.header.insertion_units != actual.header.insertion_units {
        issues.push("insertion_units".into());
    }
    let layouts = crate::collect_layouts(actual);
    if crate::collect_layouts(expected).iter().any(|(name, _)| {
        !layouts
            .iter()
            .any(|(out, _)| out.eq_ignore_ascii_case(name))
    }) {
        issues.push("layouts".into());
    }
    let mut layers_missing = 0usize;
    let mut layers_changed = 0usize;
    for l in expected.layers.iter() {
        let Some(saved) = actual.layers.get(&l.name) else {
            layers_missing += 1;
            continue;
        };
        if l.is_frozen() != saved.is_frozen()
            || !conservation::same_linetype(&l.line_type, &saved.line_type)
            || l.line_weight != saved.line_weight
            || l.flags.frozen_in_new_viewport != saved.flags.frozen_in_new_viewport
            || l.is_off() != saved.is_off()
            || l.is_locked() != saved.is_locked()
            || l.is_plottable != saved.is_plottable
            || l.color != saved.color
            || l.transparency != saved.transparency
        {
            layers_changed += 1;
        }
    }
    if layers_missing > 0 {
        issues.push("layers".into());
    }
    if layers_changed > 0 {
        issues.push(format!("layer_props({layers_changed})"));
    }
    if expected
        .app_ids
        .iter()
        .any(|a| !actual.app_ids.contains(&a.name))
    {
        issues.push("appids".into());
    }
    if expected
        .dim_styles
        .iter()
        .any(|s| !actual.dim_styles.contains(&s.name))
    {
        issues.push("dim_styles".into());
    }
    let mut text_styles = conservation::Changes::default();
    // Several SHX shape records can legitimately share the empty name.
    let by_handle: std::collections::HashMap<_,_> =
        actual.text_styles.iter().map(|s| (s.handle,s)).collect();
    let mut ordered = actual.text_styles.iter();
    for style in expected.text_styles.iter() {
        let saved = if indexed { ordered.next() } else { by_handle.get(&style.handle).copied() };
        if saved.is_none_or(|s| {
            style.name != s.name || style.flags != s.flags
                || style.font_file != s.font_file || style.big_font_file != s.big_font_file
                || style.true_type_font != s.true_type_font || style.is_vertical != s.is_vertical
                || style.is_shape_file != s.is_shape_file || style.annotative != s.annotative
                || !conservation::close(style.height, s.height)
                || !conservation::close(style.width_factor, s.width_factor)
                || !conservation::close(style.oblique_angle, s.oblique_angle)
        }) {
            text_styles.record(style.handle);
        }
    }
    if indexed && ordered.next().is_some() {
        issues.push("extra_text_styles".into());
    }
    text_styles.report("text_style_content", &mut issues);
    let mut blocks = 0usize;
    let mut xrefs = 0usize;
    let mut block_content = conservation::Changes::default();
    // DXF may materialize implicit sort keys, so compare effective order.
    let before_order = crate::rich_ir::SortOrderIndex::build(expected);
    let after_order = crate::rich_ir::SortOrderIndex::build(actual);
    // DWG can renumber flagged anonymous records on reopen.
    let anonymous_blocks: std::collections::HashMap<_,_> = actual.block_records.iter()
        .filter(|b| b.flags.anonymous && !b.handle.is_null())
        .map(|b| (b.handle, b)).collect();
    let mut renumbered = std::collections::HashMap::new();
    for br in expected.block_records.iter() {
        let saved = if br.flags.anonymous && !br.handle.is_null() {
            anonymous_blocks.get(&br.handle).copied()
                .filter(|b| conservation::same_block_identity(expected, actual, br, b))
        } else {
            actual.block_records.get(&br.name)
        };
        let Some(saved) = saved else {
            blocks += 1;
            continue;
        };
        if br.name != saved.name && br.is_anonymous() && br.name.starts_with("*D") {
            renumbered.insert(br.name.as_str(), saved.name.as_str());
        }
        if ids.block(br.handle) != saved.handle
            || br.entity_handles != saved.entity_handles
            || before_order.handle_view(br.handle,&br.entity_handles)
                != after_order.handle_view(saved.handle,&saved.entity_handles)
            || br.units != saved.units
            || br.explodable != saved.explodable
            || br.scale_uniformly != saved.scale_uniformly
            || !conservation::near(br.base_point, saved.base_point)
        {
            block_content.record(br.handle);
        }
        if br.xref_path != saved.xref_path
            || br.flags.is_xref != saved.flags.is_xref
            || br.flags.is_xref_overlay != saved.flags.is_xref_overlay
        {
            xrefs += 1;
        }
    }
    block_content.report("block_content", &mut issues);
    let mut extra = conservation::Changes::default();
    for e in actual.entities() {
        if expected.get_entity(e.common().handle).is_none() {
            extra.record(e.common().handle);
        }
    }
    extra.report("unexpected_entities", &mut issues);
    let mut missing = conservation::Changes::default();
    let mut common = conservation::Changes::default();
    let mut geometry = conservation::Changes::default();
    let mut attributes = conservation::Changes::default();
    let mut dangling_xdata: Vec<String> = Vec::new();
    let mut live_xdata_lost: Vec<String> = Vec::new();
    let mut other_xdata = 0usize;
    let mut dstyle = 0usize;
    let mut lossy_entities_count = 0usize;
    for e in expected.entities() {
        let handle = e.common().handle;
        let Some(saved) = actual.get_entity(handle) else {
            missing.record(handle);
            lossy_entities_count += 1;
            continue;
        };
        let mut entity_lossy = false;
        let saved_common = conservation::normalize_table_roundtrip_common(actual, e, saved.common());
        if crate::dxftype_name(e) != crate::dxftype_name(saved)
            || !conservation::same_owned(e.common(), saved_common.as_ref(), ids.block(e.common().owner_handle))
        {
            common.record(handle);
            entity_lossy = true;
        }
        let same = if cad_kernel::as_insert(e).is_some() {
            conservation::same_insert(expected, actual, e, saved)
        } else if let EntityType::Dimension(dim) = e {
            if let Some(name) = renumbered.get(dim.base().block_name.as_str()) {
                let mut normalized = dim.clone();
                normalized.base_mut().block_name = (*name).into();
                conservation::same_payload(&EntityType::Dimension(normalized), saved)
            } else {
                conservation::same_payload(e, saved)
            }
        } else {
            conservation::same_payload(e, saved)
        };
        if !same {
            geometry.record(handle);
            entity_lossy = true;
        }
        if !conservation::same_attributes(e, saved) {
            attributes.record(handle);
            entity_lossy = true;
        }
        let before_live = live_xdata_lost.len();
        let before_other = other_xdata;
        if !entity_version_marker_stripped(saved, actual.version, &e.common().extended_data) {
            classify_xdata_diff(&format!("entity {:X}", handle.value()), &e.common().extended_data, &saved.common().extended_data, &known_handles, &mut dangling_xdata, &mut live_xdata_lost, &mut other_xdata);
        }
        if let (Some(a), Some(b)) = (cad_kernel::as_insert(e), cad_kernel::as_insert(saved)) {
            for attr_a in &a.attributes {
                if attr_a.common.extended_data.is_empty() {
                    continue;
                }
                let matched_b = b
                    .attributes
                    .iter()
                    .find(|x| x.common.handle == attr_a.common.handle);
                if let Some(attr_b) = matched_b {
                    classify_xdata_diff(
                        &format!("attrib {:X}", attr_a.common.handle.value()),
                        &attr_a.common.extended_data,
                        &attr_b.common.extended_data,
                        &known_handles,
                        &mut dangling_xdata,
                        &mut live_xdata_lost,
                        &mut other_xdata,
                    );
                } else {
                    other_xdata += 1;
                }
            }
        }
        if live_xdata_lost.len() > before_live || other_xdata > before_other {
            entity_lossy = true;
        }
        if let (EntityType::Dimension(a), EntityType::Dimension(b)) = (e, saved) {
            if a.base().style_name != b.base().style_name
                || crate::dimensions_scale::resolve_dim_style_overrides(expected, a)
                    != crate::dimensions_scale::resolve_dim_style_overrides(actual, b)
            {
                dstyle += 1;
                entity_lossy = true;
            }
        }
        if entity_lossy {
            lossy_entities_count += 1;
        }
    }
    missing.report("missing_entities", &mut issues);
    common.report("entity_properties", &mut issues);
    geometry.report("entity_geometry", &mut issues);
    attributes.report("entity_attributes", &mut issues);
    let actual_known_handles = collect_known_handles(actual);
    let mut entries: Vec<_> = expected.object_xdata.iter().collect();
    entries.sort_unstable_by_key(|(h, _)| h.value());
    for (&h, exp_xd) in entries {
        if exp_xd.is_empty() || !actual_known_handles.contains(&h) {
            continue;
        }
        let empty = acadrust::xdata::ExtendedData::default();
        let act_xd = actual.object_xdata.get(&h).unwrap_or(&empty);
        if legacy_style_xdata(expected, actual, h, exp_xd, act_xd) {
            continue;
        }
        classify_xdata_diff(
            &format!("object {:X}", h.value()),
            exp_xd,
            act_xd,
            &known_handles,
            &mut dangling_xdata,
            &mut live_xdata_lost,
            &mut other_xdata,
        );
    }
    let left_out = super::default_styles::LeftOut::find(expected, actual);
    let mut objects_missing = 0usize;
    let mut object_content = conservation::Changes::default();
    for (h, obj) in crate::iter_object_entries_deterministic(expected) {
        if expected.is_unwritten_object(obj) || left_out.explains(h, obj, actual) {
            continue;
        }
        match actual.objects.get(&ids.object(h)) {
            None => objects_missing += 1,
            Some(saved)
                if !ids.same_object(obj, saved)
                    && !super::references::same_recompose_record(expected, actual, h, obj, saved) =>
            {
                object_content.record(h)
            }
            _ => {}
        }
    }
    object_content.report("object_content", &mut issues);
    for (name, count) in [
        ("blocks", blocks),
        ("xrefs", xrefs),
        ("objects", objects_missing),
        ("xdata", other_xdata),
        ("dstyle", dstyle),
    ] {
        if count > 0 {
            issues.push(format!("{name}({count})"));
        }
    }
    if !live_xdata_lost.is_empty() {
        let sample = live_xdata_lost
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        issues.push(format!(
            "xdata_live_handle_lost({}: {sample})",
            live_xdata_lost.len()
        ));
    }
    if !dangling_xdata.is_empty() {
        let sample = dangling_xdata
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        issues.push(format!(
            "xdata_dangling_handle_zeroed({}: {sample})",
            dangling_xdata.len()
        ));
    }
    WritebackFidelityReport {
        issues,
        lossy_entities_count,
    }
}

/// Verify document-level settings (point display, wipeout frame, dimension style metrics,
/// paper-space layout plot configuration, and viewport parameters) survived writeback intact.
/// Shared by `drawing::create`, `drawing::edit`, and `health_annotate` readback verification.
pub(crate) fn verify_doc_settings(
    expected: &CadDocument,
    actual: &CadDocument,
) -> Result<(), crate::CadError> {
    use acadrust::objects::ObjectType;
    verify_code_page(expected, actual)?;
    let near = |a: f64, b: f64| (a - b).abs() <= 1e-12 * a.abs().max(b.abs()).max(1.);
    if expected.header.point_display_mode != actual.header.point_display_mode
        || !near(
            expected.header.point_display_size,
            actual.header.point_display_size,
        )
    {
        return Err(crate::CadError::runtime("point display settings changed"));
    }
    if expected.wipeout_frame() != actual.wipeout_frame() {
        return Err(crate::CadError::runtime("wipeout frame setting changed"));
    }
    for style in expected.dim_styles.iter() {
        let saved = actual
            .dim_styles
            .get(&style.name)
            .ok_or_else(|| crate::CadError::runtime("missing dimension style"))?;
        if !near(style.dimtxt, saved.dimtxt)
            || !near(style.dimasz, saved.dimasz)
            || !near(style.dimtsz, saved.dimtsz)
            || !near(style.dimexe, saved.dimexe)
            || !near(style.dimexo, saved.dimexo)
            || !near(style.dimgap, saved.dimgap)
            || style.dimdec != saved.dimdec
            || style.dimadec != saved.dimadec
        {
            return Err(crate::CadError::runtime(format!(
                "dimension style changed: {}",
                style.name
            )));
        }
    }
    let ids = super::r12::Identities::new(expected, actual);
    for obj in expected.objects.values() {
        if let ObjectType::Layout(l) = obj {
            if l.viewports.is_empty() {
                continue;
            }
            let saved = actual
                .objects
                .values()
                .find_map(|o| match o {
                    ObjectType::Layout(v) if v.name == l.name => Some(v),
                    _ => None,
                })
                .ok_or_else(|| crate::CadError::runtime("layout missing"))?;
            if !near(l.paper_width, saved.paper_width)
                || !near(l.paper_height, saved.paper_height)
                || l.plot_paper_units != saved.plot_paper_units
                || l.plot_type != saved.plot_type
                || l.plot_rotation != saved.plot_rotation
                || l.plot_style_sheet != saved.plot_style_sheet
                || l.plot_flags.print_lineweights != saved.plot_flags.print_lineweights
                || l.plot_flags.plot_plot_styles != saved.plot_flags.plot_plot_styles
                || !near(l.plot_origin_x, saved.plot_origin_x)
                || !near(l.plot_origin_y, saved.plot_origin_y)
                || !near(l.plot_scale_numerator, saved.plot_scale_numerator)
                || !near(l.plot_scale_denominator, saved.plot_scale_denominator)
                || ids.block(l.block_record) != saved.block_record
            {
                return Err(crate::CadError::runtime(format!(
                    "layout settings changed: {}",
                    l.name
                )));
            }
        }
    }
    for e in expected
        .entities()
        .filter(|e| matches!(e, EntityType::Viewport(_)))
    {
        let saved = actual
            .get_entity(e.common().handle)
            .ok_or_else(|| crate::CadError::runtime("viewport missing"))?;
        if !conservation::same_payload(e, saved) {
            return Err(crate::CadError::runtime("viewport changed"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod legacy_style_tests {
    use super::*;
    use acadrust::{
        objects::{ObjectType, VisualStyle},
        xdata::{ExtendedData, ExtendedDataRecord, XDataValue},
        DxfVersion,
    };

    #[test]
    fn marker_is_specific_to_the_version_object_application_and_payload() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1021);
        doc.dwg_source_version = Some(doc.version);
        let mut style = VisualStyle::new();
        let id = doc.allocate_handle();
        style.handle = id;
        doc.objects.insert(id, ObjectType::VisualStyle(style));
        let payload = |app: &str, marker: Option<i16>, number: i16| {
            let mut data = ExtendedData::default();
            let mut record = ExtendedDataRecord::new(app);
            if let Some(version) = marker {
                record.add_value(XDataValue::String("AcDbSavedByObjectVersion".into()));
                record.add_value(XDataValue::Integer16(version));
            }
            record.add_value(XDataValue::Integer16(number));
            data.add_record(record);
            data
        };
        let old = payload("ACAD", None, 7);
        let saved = payload("ACAD", Some(0), 7);
        assert!(legacy_style_xdata(&doc, &doc, id, &old, &saved));
        for bad in [
            payload("ACAD", Some(1), 7),
            payload("ACAD", Some(0), 8),
            payload("OTHER", Some(0), 7),
        ] {
            assert!(!legacy_style_xdata(&doc, &doc, id, &old, &bad));
        }
        let mut changed = doc.clone();
        changed.objects.remove(&id);
        assert!(!legacy_style_xdata(&doc, &changed, id, &old, &saved));
        doc.version = DxfVersion::AC1024;
        doc.dwg_source_version = Some(doc.version);
        assert!(!legacy_style_xdata(&doc, &doc, id, &old, &saved));
    }
}
