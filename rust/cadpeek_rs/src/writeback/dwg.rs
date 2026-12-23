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
        if saved.get(key) != Some(*h)
            || !matches!(
                (name, style),
                ("ACAD_MLEADERSTYLE", Some(ObjectType::MultiLeaderStyle(_)))
                    | ("ACAD_TABLESTYLE", Some(ObjectType::TableStyle(_)))
            )
            || actual.objects.get(h) != style
        {
            return Err(loss(format!("Changed {name} entry {key} at {h}")));
        }
    }
    Ok(())
}

pub(super) fn verify(expected: &CadDocument, actual: &CadDocument) -> Result<(), CadError> {
    if actual.layers.iter().next().is_none_or(|l| l.name != "0") {
        return Err(loss("DWG layer 0 must be first"));
    }
    if !expected
        .layers
        .iter()
        .map(|l| (l.handle, &l.name))
        .eq(actual.layers.iter().map(|l| (l.handle, &l.name)))
    {
        return Err(loss("DWG layer control order or membership changed"));
    }
    for key in ["ACAD_MLEADERSTYLE", "ACAD_TABLESTYLE"] {
        verify_dictionary(expected, actual, key)?;
    }
    for (handle, object) in &expected.objects {
        if !actual
            .objects
            .get(handle)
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
                n.style_handle.is_some_and(|h| matches!(actual.objects.get(&h), Some(ObjectType::MultiLeaderStyle(_))))),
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
            if !ok || expected.objects.get(&h) != actual.objects.get(&h) {
                return Err(loss(format!(
                    "Changed DWG style {h} referenced by entity {id}"
                )));
            }
        }
    }
    Ok(())
}
