//! A straight pick can occupy a finite part of a closed or mixed source.
//! Keep its native span. The rest of the source must stay clear of the cut.
use super::{identity, lines, polyline};
use crate::{
    drawing::{geometry, path::Path},
    CadError,
};
use acadrust::{CadDocument, EntityType, Handle};
use geo::{Intersects, Polygon};
use kurbo::{Line, Shape};
use std::collections::BTreeSet;

fn extended(entity: &EntityType) -> bool {
    matches!(entity, EntityType::LwPolyline(p)
        if p.is_closed || p.vertices.iter().any(|v| v.bulge != 0.))
}

pub(super) fn spans(doc: &CadDocument, h: Handle) -> Result<Vec<Line>, CadError> {
    let entity = doc
        .get_entity(h)
        .ok_or_else(|| CadError::invalid_args("missing support"))?;
    if !extended(entity) {
        return polyline::spans(doc, h);
    }
    let path = Path::new(entity).map_err(CadError::invalid_args)?;
    // Do not deduplicate: two occurrences on a closed path are two
    // possible owners, even when they run in opposite directions.
    Ok(path
        .spans
        .iter()
        .filter(|s| s.arc.is_none())
        .map(|s| s.chord)
        .collect())
}

pub(super) fn check_cut(
    doc: &CadDocument,
    handles: &[Handle],
    fixed: &[(usize, Line)],
    neighbours: [usize; 2],
    cut: [Line; 2],
) -> Result<(), CadError> {
    let mut checked = BTreeSet::new();
    let mut sweep = None;
    for &(index, _) in fixed {
        let h = handles[index];
        if !checked.insert(h) {
            continue;
        }
        let entity = doc
            .get_entity(h)
            .ok_or_else(|| CadError::invalid_args("missing support"))?;
        if !extended(entity) {
            continue;
        }
        let area = match &sweep {
            Some(p) => p,
            None => sweep.insert(lines::polygon(&[
                cut[0].p0, cut[0].p1, cut[1].p1, cut[1].p0,
            ])?),
        };
        let path = Path::new(entity).map_err(CadError::invalid_args)?;
        for span in path.spans {
            if span.arc.is_none()
                && neighbours.iter().any(|&j| {
                    handles[j] == h
                        && fixed.binary_search_by_key(&j, |v| v.0).is_ok_and(|k| {
                            identity::edge(span.chord.p0, span.chord.p1)
                                == identity::edge(fixed[k].1.p0, fixed[k].1.p1)
                        })
                })
            {
                continue;
            }
            if intersects(area, span) {
                return Err(CadError::invalid_args(
                    "HATCH cut encounters another polyline span",
                ));
            }
        }
    }
    Ok(())
}

fn intersects(area: &Polygon, span: geometry::Span) -> bool {
    if let Some(arc) = span.arc {
        // Conservative enclosure. A chord alone misses circular excursions.
        let b = arc.bounding_box();
        return !b.is_finite() || area.intersects(&geo::Rect::new([b.x0, b.y0], [b.x1, b.y1]));
    }
    area.intersects(&geo::Line::new(
        geometry::coords(span.chord.p0),
        geometry::coords(span.chord.p1),
    ))
}
