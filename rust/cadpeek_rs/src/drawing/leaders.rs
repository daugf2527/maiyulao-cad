//! LEADER and MULTILEADER in `delete`, `move`, `copy` and `set`. Change every stored point or
//! none, and compare the points in the saved file. Never leave a link behind.
use super::{batch::Batch, entities::point, schema::Point};
use crate::{writeback, CadError};
use acadrust::{
    entities::{
        multileader::{
            FlowDirectionType, LeaderContentType, TextAlignmentType, TextAttachmentDirectionType,
            TextAttachmentPointType, TextAttachmentType,
        },
        MultiLeader,
    },
    CadDocument, EntityType, Handle, Vector3,
};
use std::{collections::BTreeSet, f64::consts::PI};

pub(super) fn is_leader(e: &EntityType) -> bool {
    matches!(e, EntityType::Leader(_) | EntityType::MultiLeader(_))
}

fn linked<'a>(doc: &'a CadDocument, e: &EntityType) -> Option<(Handle, Option<&'a EntityType>)> {
    let EntityType::Leader(leader) = e else {
        return None;
    };
    let h = leader.annotation_handle;
    (!h.is_null()).then(|| (h, doc.get_entity(h)))
}

fn name(h: Handle, e: Option<&EntityType>) -> String {
    let etype = e.map_or("missing object", |e| e.as_entity().entity_type());
    format!("{etype} {:X}", h.value())
}

/// Why `delete` cannot take this object. The caller has already checked its owner, layer,
/// extension dictionary and reactors.
pub(super) fn delete_blocker(doc: &CadDocument, e: &EntityType) -> Option<String> {
    if let EntityType::MultiLeader(m) = e {
        return content_blocker(m);
    }
    let (h, target) = linked(doc, e)?;
    let common = target?.common();
    // The text only loses its link, but that also changes the text.
    if common.reactors.contains(&e.common().handle)
        && doc.layers.get(&common.layer).is_none_or(|l| l.is_locked())
    {
        return Some(format!("linked {} is on locked or missing layer {}", name(h, target), common.layer));
    }
    None
}

/// Why `move` and `copy` cannot take this object.
pub(super) fn move_blocker(doc: &CadDocument, e: &EntityType) -> Option<String> {
    if let Some((h, target)) = linked(doc, e) {
        return Some(format!("LEADER is linked to {}, which would not follow", name(h, target)));
    }
    let planar = match e {
        EntityType::Leader(l) => l.normal == Vector3::UNIT_Z,
        EntityType::MultiLeader(m) => {
            if let Some(reason) = content_blocker(m) {
                return Some(reason);
            }
            m.context.text_normal == Vector3::UNIT_Z && !m.context.normal_reversed
        }
        _ => false,
    };
    (!planar).then(|| "leader is not in the XY plane".to_owned())
}

/// Annotative scales keep more copies of the object, each with its own geometry and text.
pub(super) fn scale_blocker(e: &EntityType) -> Option<String> {
    let EntityType::MultiLeader(m) = e else {
        return None;
    };
    (m.enable_annotation_scale || m.context.scale_handle.is_some_and(|h| !h.is_null()))
        .then(|| "annotative MULTILEADER is not supported".to_owned())
}

/// Block content has its place in a matrix too. That cannot be proved complete, so refuse it.
fn content_blocker(m: &MultiLeader) -> Option<String> {
    let c = &m.context;
    let text_only = matches!(m.content_type, LeaderContentType::MText | LeaderContentType::None);
    if !text_only || c.has_block_contents || !m.block_attributes.is_empty() {
        return Some("MULTILEADER with block or tolerance content is not supported".to_owned());
    }
    let identity: [f64; 16] = std::array::from_fn(|i| if i % 5 == 0 { 1. } else { 0. });
    (c.transform_matrix != identity).then(|| "MULTILEADER with a transformation matrix is not supported".to_owned())
}

/// The first line of MTEXT content: whether it has the height of the object, and whether more
/// lines follow.
fn first_line(text: &str) -> (bool, bool) {
    let mut plain = true;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\n' => return (plain, true),
            '\\' => match chars.next() {
                Some('P' | 'N' | 'X') => return (plain, true),
                Some('H' | 'S') => plain = false,
                _ => {}
            },
            // Other uses of a caret, as in 2^16, are text.
            '^' if chars.as_str().starts_with(['J', 'M']) => return (plain, true),
            _ => {}
        }
    }
    (plain, false)
}

/// Whether two directions are the same (1), opposite (-1) or neither (0).
fn along(a: Vector3, b: Vector3) -> f64 {
    let (dot, size) = (a.dot(&b), a.length() * b.length());
    let angle = (a.x * b.y - a.y * b.x).atan2(dot).abs();
    if size > 0. && angle.min(PI - angle) <= 1e-9 { dot.signum() } else { 0. }
}

/// Whether the leader lines still end at the text when its words change. The file stores the
/// corner of the text and the ends of the lines, and no edit here moves either. So the text has
/// to start at the lines, and it may only grow away from them.
fn stays_attached(m: &MultiLeader, next: &str) -> bool {
    use {TextAlignmentType as Align, TextAttachmentPointType as Corner, TextAttachmentType as At};
    let c = &m.context;
    let ((plain, more), (_, next_more)) = (first_line(&c.text_string), first_line(next));
    let one_line = c.text_width == 0. && !more && !next_more;
    let holds = |at: At| match at {
        At::TopOfTopLine => true,
        At::MiddleOfTopLine => plain,
        At::MiddleOfText | At::MiddleOfBottomLine | At::BottomOfBottomLine => plain && one_line,
        _ => false,
    };
    // AutoCAD draws the text from this corner, whatever the alignment says. From a centered one,
    // as `add` stored it in 12.5.0 and before, a longer text grows over the lines.
    let left = c.text_alignment == Align::Left
        && matches!(c.text_attachment_point, Corner::TopLeft | Corner::MiddleLeft | Corner::BottomLeft);
    let right = c.text_alignment == Align::Right
        && matches!(c.text_attachment_point, Corner::TopRight | Corner::MiddleRight | Corner::BottomRight);
    let meets = |side: f64| {
        (side > 0. && left && holds(c.text_left_attachment))
            || (side < 0. && right && holds(c.text_right_attachment))
    };
    let turned = Vector3::new(c.text_rotation.cos(), c.text_rotation.sin(), 0.);
    m.text_attachment_direction == TextAttachmentDirectionType::Horizontal
        && c.text_flow_direction != FlowDirectionType::Vertical
        && c.column_type == 0
        && along(turned, c.text_direction) > 0.
        && c.leader_roots.iter().all(|root| {
            root.text_attachment_direction == TextAttachmentDirectionType::Horizontal
                && meets(along(root.direction, c.text_direction))
        })
}

/// Why a MULTILEADER cannot take `next`, which is encoded MTEXT content.
pub(super) fn text_blocker(m: &MultiLeader, next: &str) -> Option<String> {
    if let Some(reason) = content_blocker(m) {
        return Some(reason);
    }
    if m.text().is_none() {
        return Some("MULTILEADER has no text to replace".to_owned());
    }
    (!stays_attached(m, next)).then(|| {
        "the leader lines of this MULTILEADER would not meet the new text; it needs a new layout".to_owned()
    })
}

/// Every point that a file stores for a leader, except the origin of a LEADER. The place of
/// block content is left out: it is unused without a block, and a block is refused.
fn each_point(e: &mut EntityType, f: &mut dyn FnMut(&mut Vector3)) {
    match e {
        EntityType::Leader(l) => l.vertices.iter_mut().for_each(f),
        EntityType::MultiLeader(m) => {
            let c = &mut m.context;
            f(&mut c.content_base_point);
            f(&mut c.text_location);
            f(&mut c.base_point);
            for root in &mut c.leader_roots {
                f(&mut root.connection_point);
                let lines = root.lines.iter_mut().flat_map(|line| {
                    line.points.iter_mut().chain(
                        // The first list repeats the first entry of the second one.
                        line.break_points
                            .iter_mut()
                            .chain(line.break_infos.iter_mut().flat_map(|i| &mut i.break_points))
                            .flat_map(|b| [&mut b.start_point, &mut b.end_point]),
                    )
                });
                let breaks = root.break_points.iter_mut();
                breaks.flat_map(|b| [&mut b.start_point, &mut b.end_point]).chain(lines).for_each(&mut *f);
            }
        }
        _ => {}
    }
}

/// Some files keep a picture of a leader for programs that do not know the type. It has its own
/// coordinates, text and colors, so after an edit it would show the leader as it was.
pub(super) fn drop_stored_graphics(e: &mut EntityType) {
    if is_leader(e) {
        e.common_mut().graphic_data = None;
    }
}

fn points(e: &EntityType) -> Vec<Vector3> {
    let mut out = Vec::new();
    each_point(&mut e.clone(), &mut |p| out.push(*p));
    out
}

/// `None` when a point is too far away to show the displacement.
pub(super) fn translated(e: &EntityType, delta: Point) -> Option<EntityType> {
    let by = point(delta);
    let mut exact = true;
    let mut shift = |p: &mut Vector3| {
        let q = *p + by;
        exact &= (by.x == 0. || q.x != p.x) && (by.y == 0. || q.y != p.y);
        *p = q;
    };
    let mut next = e.clone();
    each_point(&mut next, &mut shift);
    if let EntityType::Leader(l) = &mut next {
        // Zero means that the file has none. The DWG writer then stores the first vertex.
        if l.origin != Vector3::ZERO {
            shift(&mut l.origin);
        }
    }
    // XDATA can hold positions too. Take them from the library, which moves them for every type.
    let mut moved = e.clone();
    moved.translate(by);
    next.common_mut().extended_data = moved.common().extended_data.clone();
    next.common_mut().raw_record = None;
    drop_stored_graphics(&mut next);
    exact.then_some(next)
}

/// Take the link to a deleted LEADER off its text.
pub(super) fn unlink(doc: &mut CadDocument, batch: &mut Batch, h: Handle) {
    let Some((text, Some(target))) = doc.get_entity(h).and_then(|e| linked(doc, e)) else {
        return;
    };
    if !target.common().reactors.contains(&h) {
        return;
    }
    if let Some(target) = doc.get_entity_mut(text) {
        let common = target.common_mut();
        common.reactors.retain(|id| *id != h);
        common.raw_record = None;
        batch.retired_links.insert((text, h), "reactor");
        batch.geometry_kept.insert(text);
        batch.unlinked.insert(text);
    }
}

fn same_points(expected: &EntityType, saved: &EntityType) -> bool {
    let (a, b) = (points(expected), points(saved));
    let same = a.len() == b.len() && a.iter().zip(&b).all(|(p, q)| p.z == q.z && writeback::near(*p, *q));
    if let (EntityType::MultiLeader(x), EntityType::MultiLeader(y)) = (expected, saved) {
        let (c, d) = (&x.context, &y.context);
        return same
            && c.transform_matrix == d.transform_matrix
            && c.block_content_location == d.block_content_location
            && x.block_attributes == y.block_attributes;
    }
    let (EntityType::Leader(x), EntityType::Leader(y)) = (expected, saved) else {
        return false;
    };
    // Only DWG stores the origin, by default as a copy of the first vertex.
    let origin = if x.origin == Vector3::ZERO { x.vertices.first().copied() } else { Some(x.origin) };
    same && (y.origin == Vector3::ZERO || origin.is_some_and(|p| writeback::near(p, y.origin)))
}

/// The general readback does not compare the base points and breaks of a leader.
pub(super) fn verify(working: &CadDocument, read: &CadDocument, batch: &Batch) -> Result<(), CadError> {
    for h in batch.modified.iter().copied().chain(batch.created_handles()) {
        let Some(expected) = working.get_entity(h).filter(|e| is_leader(e)) else {
            continue;
        };
        let same = |saved: &EntityType| {
            same_points(expected, saved) && saved.common().graphic_data == expected.common().graphic_data
        };
        if !read.get_entity(h).is_some_and(same) {
            return Err(CadError::lossy_write_refused(format!("leader {:X} changed on readback", h.value())));
        }
    }
    Ok(())
}

/// Texts that only lost the link to a deleted LEADER. diff does not compare links.
pub(super) fn released(original: &CadDocument, read: &CadDocument, batch: &Batch) -> BTreeSet<Handle> {
    let only_link = |h: &Handle| {
        let (Some(before), Some(after)) = (original.get_entity(*h), read.get_entity(*h)) else {
            return false;
        };
        let mut expected = before.common().clone();
        expected.reactors.retain(|id| !batch.deleted.contains(id));
        writeback::same_common(&expected, after.common()) && writeback::same_geometry_payload(before, after)
    };
    batch.unlinked.iter().copied().filter(only_link).collect()
}
