//! A single straight cutting edge leaves exactly one retained segment.
//! This preserves the Start/End identities, without treating the edit as a move.
use super::{handle, line, Batch, CadDocument, Command, EntityType, Handle};
use crate::drawing::{dim_links, relink};

pub(super) fn prepare(
    doc: &CadDocument,
    batch: &mut Batch,
    cmd: &Command,
) -> Result<(Handle, kurbo::Line), String> {
    let (key, edge) = match cmd {
        Command::Trim {
            handle_hex,
            against,
            ..
        } => {
            let [edge] = against.as_slice() else {
                return Err("preserve needs one straight cutting edge".into());
            };
            (handle_hex, edge)
        }
        Command::Extend { handle_hex, to, .. } => (handle_hex, to),
        _ => return Err("expected trim or extend".into()),
    };
    let h = handle(key)?;
    let boundary = batch.source(doc, edge)?;
    line(boundary)?;
    if boundary.common().handle == h {
        return Err("cannot cut a line against itself".into());
    }
    // Validate the ordinary LINE constraints on a private copy. Keep the
    // actual support and every reciprocal reactor intact throughout the cut.
    let (_, original) = relink::source(doc, h)?;
    let ids = &doc.get_entity(h).ok_or("missing LINE")?.common().reactors;
    if ids.is_empty() {
        return Err("preserve needs a dimensioned LINE".into());
    }
    for &id in ids {
        if !dim_links::references(doc, id, h) {
            return Err("expected only direct DIMASSOC endpoints".into());
        }
        relink::endpoints::validate(doc, id)?;
    }
    batch.endpoint_edit = Some(h);
    Ok((h, original))
}

pub(super) fn target<'a>(
    doc: &'a CadDocument,
    batch: &Batch,
    h: Handle,
) -> Result<&'a EntityType, String> {
    if batch.endpoint_edit == Some(h) {
        doc.get_entity(h)
            .ok_or_else(|| "missing validated support".into())
    } else {
        super::target(doc, h)
    }
}
