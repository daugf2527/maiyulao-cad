//! Rebuild only proven partial HATCH translations. Preserve path encoding,
//! order, support references, valid seeds and pattern origin.
mod circles;
mod clipped;
mod closed;
pub(super) use closed::validate_bulged_rings;
mod identity;
pub(super) mod lines;
mod mixed;
mod polyline;
mod polyline_fixed;

mod arc_reconnect;
mod reconnect;
mod repartition;
mod spline_reconnect;
pub(super) use identity::{ordered,validate_seeds};
pub(super) use reconnect::{Proof, SupportChange, reconnect, validate_path, verify_reconnected};
pub(super) use repartition::{repartition, replace_support, segments, store_region, verify_line_paths};
pub(super) use lines::verify_supports;

use super::{
    associative::{HatchUpdate, Similarity},
    batch::Batch,
};
use crate::CadError;
use acadrust::{CadDocument, EntityType, Handle};
use std::collections::BTreeSet;

pub(super) fn rebuild(
    original: &CadDocument,
    doc: &mut CadDocument,
    batch: &Batch,
    id: Handle,
    handles: &BTreeSet<Handle>,
) -> Result<HatchUpdate, CadError> {
    let Some(EntityType::Hatch(old)) = original.get_entity(id) else {
        return Err(CadError::invalid_args("missing hatch"));
    };
    if batch.modified.contains(&id) {
        return Err(CadError::invalid_args("expected only boundary edits"));
    }
    let only_translations = handles.iter().all(|h| {
        !batch.modified.contains(h)
            || (batch.touch_count(*h) == 1
                && matches!(batch.similarities.get(h), Some(Similarity::Translate(_))))
    });
    let mut paths = old.paths.clone();
    let mut seeds = old.seed_points.clone();
    verify_supports(original, id)?;
    if only_translations
        && handles
            .iter()
            .all(|h| matches!(original.get_entity(*h), Some(EntityType::Circle(_))))
    {
        circles::update(original, doc, &mut paths, &mut seeds)?;
    } else if closed::applies(original, old, handles, only_translations) {
        closed::update(original, doc, batch, &mut paths, &old.seed_points)?;
    } else if !only_translations {
        return Err(CadError::invalid_args(
            "expected only boundary translations",
        ));
    } else if handles
        .iter()
        .any(|h| matches!(original.get_entity(*h), Some(EntityType::Circle(_))))
    {
        mixed::update(original, doc, batch, &mut paths, &old.seed_points)?;
    } else {
        lines::update(original, doc, batch, &mut paths, &old.seed_points)?;
    }
    if paths != old.paths || seeds != old.seed_points {
        let Some(EntityType::Hatch(h)) = doc.get_entity_mut(id) else {
            return Err(CadError::runtime("lost hatch"));
        };
        h.paths.clone_from(&paths);
        h.seed_points.clone_from(&seeds);
        h.common.raw_record = None;
    }
    Ok(HatchUpdate::Loops { paths, seeds })
}
