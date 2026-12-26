//! Structural checks shared by native DWG rewrites, before publication.
use crate::CadError;
use acadrust::{objects::ObjectType, CadDocument, EntityType, Handle};

fn loss(reason: impl Into<String>) -> CadError {
    CadError::lossy_write_refused(reason.into())
}

fn dictionary(
    doc: &CadDocument,
    handle: Handle,
) -> Result<&acadrust::objects::Dictionary, CadError> {
    match doc.objects.get(&handle) {
        Some(ObjectType::Dictionary(d)) => Ok(d),
        _ => Err(loss(format!("Missing DWG dictionary at {handle}"))),
    }
}

pub(super) fn same_style(a: Option<&ObjectType>, b: Option<&ObjectType>, version: acadrust::DxfVersion) -> bool {
    if a == b {
        return a.is_some();
    }
    let (Some(ObjectType::TableStyle(x)), Some(ObjectType::TableStyle(y))) = (a, b) else {
        return false;
    };
    // acadrust ebb1a6c5: write_table_style clears this obsolete DWG bit.
    // R2010+ also exposes the same field in the raw long on readback.
    const STALE_TABLE_STYLE_FLAG: i16 = 8;
    if x.flags.bits() & STALE_TABLE_STYLE_FLAG == 0 {
        return false;
    }
    let mut encoded = x.clone();
    encoded
        .flags
        .remove(acadrust::objects::TableStyleFlags::from_bits_retain(
            STALE_TABLE_STYLE_FLAG,
        ));
    if version >= acadrust::DxfVersion::AC1024 && encoded.modern_unknown_long1 == i32::from(x.flags.bits()) {
        encoded.modern_unknown_long1 = i32::from(encoded.flags.bits());
    }
    &encoded == y
}

/// acadrust resolves an absent named-row text style on DWG output. Accept
/// that materialization only when the same unique Standard definition survives.
fn standard_text_handle(doc: &CadDocument, saved: &CadDocument) -> Option<Handle> {
    let mut expected = doc.text_styles.get("Standard")?.clone();
    if expected.handle.is_null()
        || expected.is_shape_file
        || expected.xref_dependent
        || !expected.last_height.is_finite()
        || expected.last_height < 0.0
    {
        return None;
    }
    for drawing in [doc, saved] {
        let mut matches = drawing.text_styles.iter().filter(|s| {
            s.handle == expected.handle || s.name.eq_ignore_ascii_case("Standard")
        });
        if matches.next()?.handle != expected.handle || matches.next().is_some() {
            return None;
        }
    }
    expected.last_height = expected.effective_last_height();
    (saved.text_styles.get("Standard")? == &expected).then_some(expected.handle)
}

/// Keep the original object immutable. Model only the writer's named row
/// references and their readback mirrors, then compare the entire record.
pub(super) fn materialized_table_style(doc: &CadDocument, saved: &CadDocument, h: Handle) -> bool {
    use acadrust::objects::{DATA_CELL_STYLE, HEADER_CELL_STYLE, TITLE_CELL_STYLE};
    let (Some(ObjectType::TableStyle(style)), Some(ObjectType::TableStyle(_))) =
        (doc.objects.get(&h), saved.objects.get(&h))
    else {
        return false;
    };
    if doc.version < acadrust::DxfVersion::AC1024
        || doc.version != saved.version
        || doc.dwg_source_version != Some(doc.version)
        || saved.dwg_source_version != Some(doc.version)
        || style.template().is_some()
        || style.modern_style.as_ref().is_none_or(|base| {
            !base.cell_style.content_format.text_style.is_null()
        })
    {
        return false;
    }
    let Some(handle) = standard_text_handle(doc, saved) else {
        return false;
    };
    let mut projected = style.clone();
    let mut changed = false;
    for (_, named) in &mut projected.modern_overrides {
        let cell = &mut named.cell_style;
        let format = &mut cell.content_format;
        if !format.text_style.is_null() || cell.data_flags == 0 {
            continue;
        }
        let row = match named.name.as_str() {
            TITLE_CELL_STYLE => &mut projected.title_row_style,
            HEADER_CELL_STYLE => &mut projected.header_row_style,
            DATA_CELL_STYLE => &mut projected.data_row_style,
            _ => return false,
        };
        if row.text_style_handle.is_some()
            || row.text_style_name != "Standard"
            || cell.property_override_flags != 0
            || format.property_override_flags != 0
            || format.property_flags != 0
        {
            return false;
        }
        row.text_style_handle = Some(handle);
        format.text_style = handle;
        changed = true;
    }
    let matches = changed && same_style(
        Some(&ObjectType::TableStyle(projected)),
        saved.objects.get(&h),
        saved.version,
    );
    crate::cad_trace!("writeback.table_style", "style"=>h.value(),
        "default_text_style"=>handle.value(), "verified"=>matches);
    matches
}

// A down-saved DWG may retain this class as an opaque proxy. Keep
// same_style_reference mandatory: every payload bit and reference must match.
fn is_mleader_style(object: Option<&ObjectType>) -> bool {
    match object {
        Some(ObjectType::MultiLeaderStyle(_)) => true,
        Some(ObjectType::ProxyObject(proxy)) => {
            proxy.dxf_subclass == "cn:AcDbMLeaderStyle" && !proxy.from_dxf
        }
        _ => false,
    }
}

fn verify_dictionary(
    expected: &CadDocument,
    actual: &CadDocument,
    name: &str,
) -> Result<(), CadError> {
    let root = expected.header.named_objects_dict_handle;
    let Some(ObjectType::Dictionary(before)) = expected.objects.get(&root) else {
        return Ok(());
    };
    let Some(id) = before.get(name) else {
        return Ok(());
    };
    if actual.header.named_objects_dict_handle != root
        || dictionary(actual, root)?.get(name) != Some(id)
    {
        return Err(loss(format!("Lost or redirected {name} dictionary {id}")));
    }
    let saved = dictionary(actual, id)?;
    for (key, h) in &dictionary(expected, id)?.entries {
        let style = expected.objects.get(h);
        let valid_kind = match name {
            "ACAD_MLEADERSTYLE" => is_mleader_style(style),
            "ACAD_TABLESTYLE" => matches!(style, Some(ObjectType::TableStyle(_))),
            _ => false,
        };
        if saved.get(key) != Some(*h)
            || !valid_kind
            || !super::r12::same_style_reference(expected, actual, *h)
        {
            return Err(loss(format!("Changed {name} entry {key} at {h}")));
        }
    }
    Ok(())
}

pub(super) fn verify(expected: &CadDocument, actual: &CadDocument) -> Result<(), CadError> {
    if expected.header.code_page != actual.header.code_page {
        return Err(loss(format!(
            "DWG code page changed from {} to {}",
            expected.header.code_page, actual.header.code_page
        )));
    }
    if actual.layers.iter().next().is_none_or(|l| l.name != "0") {
        return Err(loss("DWG layer 0 must be first"));
    }
    let indexed = super::r12::native(expected, actual);
    if !expected
        .layers
        .iter()
        .map(|l| ((!indexed).then_some(l.handle), &l.name))
        .eq(actual.layers.iter().map(|l| ((!indexed).then_some(l.handle), &l.name)))
    {
        return Err(loss("DWG layer control order or membership changed"));
    }
    for key in ["ACAD_MLEADERSTYLE", "ACAD_TABLESTYLE"] {
        verify_dictionary(expected, actual, key)?;
    }
    let ids = super::r12::Identities::new(expected, actual);
    for (handle, object) in &expected.objects {
        if !actual
            .objects
            .get(&ids.object(*handle))
            .is_some_and(|saved| std::mem::discriminant(object) == std::mem::discriminant(saved))
        {
            return Err(loss(format!("Missing or retyped DWG object at {handle}")));
        }
    }
    for e in expected.entities() {
        let id = e.common().handle;
        let (style, ok) = match e {
            EntityType::MultiLeader(m) => (
                m.style_handle,
                matches!(actual.get_entity(id),
                Some(EntityType::MultiLeader(n)) if m.style_handle == n.style_handle &&
                n.style_handle.is_some_and(|h| is_mleader_style(actual.objects.get(&h)))),
            ),
            EntityType::Table(t) => (
                t.table_style_handle,
                matches!(actual.get_entity(id),
                Some(EntityType::Table(n)) if t.table_style_handle == n.table_style_handle &&
                n.table_style_handle.is_some_and(|h| matches!(actual.objects.get(&h), Some(ObjectType::TableStyle(_))))),
            ),
            _ => continue,
        };
        if let Some(h) = style.filter(|h| !h.is_null()) {
            if !ok || !super::r12::same_style_reference(expected, actual, h) {
                return Err(loss(format!(
                    "Changed DWG style {h} referenced by entity {id}"
                )));
            }
        }
    }
    Ok(())
}
