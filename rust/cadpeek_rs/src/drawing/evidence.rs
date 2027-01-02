//! Compare only within one transaction. Handle equality across unrelated
//! drawings is not evidence of identity.
use super::{
    batch::{hex, Batch},
    layout_space,
    path::Path,
    schema::Point,
};
use crate::writeback;
use acadrust::{
    entities::hatch::{Hatch, HatchGradientPattern},
    CadDocument, Color, EntityType, Handle, Vector3,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{hash_map::DefaultHasher, BTreeSet},
    hash::{Hash, Hasher},
};

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Assertion {
    ChangedHandles {
        handles: Vec<String>,
    },
    Position {
        handle_hex: String,
        #[serde(default)]
        point: Anchor,
        expected: Point,
        tolerance: f64,
    },
    Length {
        handle_hex: String,
        expected: f64,
        tolerance: f64,
    },
    Radius {
        handle_hex: String,
        expected: f64,
        tolerance: f64,
    },
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Anchor {
    #[default]
    Origin,
    Start,
    End,
}

fn radius(e: &EntityType) -> Option<f64> {
    match e {
        EntityType::Circle(c) => Some(c.radius),
        EntityType::Arc(a) => Some(a.radius),
        _ => None,
    }
}

fn position(e: &EntityType) -> Option<Vector3> {
    match e {
        EntityType::Circle(c) if c.normal == Vector3::UNIT_Z => Some(c.center),
        EntityType::Arc(a) if a.normal == Vector3::UNIT_Z => Some(a.center),
        _ => cad_kernel::as_insert(e)
            .filter(|i| i.normal == Vector3::UNIT_Z)
            .map(|i| i.insert_point),
    }
}

/// Tells two line definitions apart. Nine digits, so that saving alone does not change it.
fn line_digest(h: &Hatch) -> String {
    let mut hasher = DefaultHasher::new();
    for l in &h.pattern.lines {
        let head = [l.angle, l.base_point.x, l.base_point.y, l.offset.x, l.offset.y];
        for v in head.iter().chain(&l.dash_lengths) {
            // Adding zero makes -0 the same as 0.
            format!("{:.9e}", v + 0.0).hash(&mut hasher);
        }
        l.dash_lengths.len().hash(&mut hasher);
    }
    format!("{:016x}", hasher.finish())
}

fn gradient_facts(g: &HatchGradientPattern) -> Value {
    let colors: Vec<Value> = g
        .colors
        .iter()
        .map(|c| match c.color {
            Color::Index(aci) => json!({"pos": c.value, "aci": aci}),
            Color::Rgb { r, g, b } => json!({"pos": c.value, "rgb": [r, g, b]}),
            other => json!({"pos": c.value, "color": other.to_string()}),
        })
        .collect();
    json!({"name": g.name, "angle_deg": g.angle.to_degrees(), "shift": g.shift, "colors": colors})
}

fn facts(e: &EntityType) -> Value {
    let mut v = json!({"etype":e.as_entity().entity_type(),"layer":e.common().layer});
    if let Some(p) = position(e) {
        v["position"] = json!([p.x, p.y, p.z]);
    }
    if let Some(r) = radius(e) {
        v["radius"] = json!(r);
    }
    match e {
        EntityType::Line(l) => {
            v["from"] = json!([l.start.x, l.start.y, l.start.z]);
            v["to"] = json!([l.end.x, l.end.y, l.end.z]);
        }
        EntityType::Text(t) => v["text"] = json!(t.value),
        EntityType::MText(m) => v["text"] = json!(m.value),
        EntityType::Dimension(d) => {
            v["measurement"] = json!(d.measurement());
            v["text_override"] = json!(d.base().text_override());
        }
        EntityType::Hatch(h) => {
            v["associative"] = json!(h.is_associative);
            v["pattern"] = json!(h.pattern.name);
            if !h.is_solid {
                v["pattern_scale"] = json!(h.pattern_scale);
                v["pattern_angle"] = json!(h.pattern_angle.to_degrees());
                v["pattern_lines"] = json!({"count": h.pattern.lines.len(), "digest": line_digest(h)});
            }
            if h.gradient_color.enabled {
                v["gradient"] = gradient_facts(&h.gradient_color);
            }
            if let Some(area) = h.area().filter(|a| a.is_finite()) {
                v["area"] = json!(area);
            }
        }
        EntityType::LwPolyline(_) | EntityType::Polyline2D(_) | EntityType::Spline(_) => {
            super::derive::pedit::facts(e, &mut v)
        }
        _ => {}
    }
    if let Some(ins) = cad_kernel::as_insert(e).filter(|i| !i.attributes.is_empty()) {
        v["attributes"] = json!(ins
            .attributes
            .iter()
            .map(|a| (a.tag.clone(), a.value.clone()))
            .collect::<std::collections::BTreeMap<_, _>>());
    }
    v
}

impl Assertion {
    fn verify(
        &self,
        batch: &Batch,
        doc: &CadDocument,
        changed: &BTreeSet<Handle>,
    ) -> Result<(), String> {
        let entity = |key: &str| batch.on_layout(doc, key).map(|(e, _)| e);
        let (actual, expected, tolerance) = match self {
            Self::ChangedHandles { handles } => {
                // A group, such as a center mark's id, stands for each of its objects.
                let listed = handles
                    .iter()
                    .map(|s| batch.references(s).map_err(|e| e.message().to_owned()))
                    .collect::<Result<Vec<_>, _>>()?
                    .concat();
                let expected: BTreeSet<_> = listed.iter().copied().collect();
                if expected.len() != listed.len() || &expected != changed {
                    return Err(format!("changed_handles mismatch: expected {} unique handles, got {} changes; first difference {:?}",
                        listed.len(), changed.len(), expected.symmetric_difference(changed).next().copied().map(hex)));
                }
                return Ok(());
            }
            Self::Position {
                handle_hex,
                point,
                expected,
                tolerance,
            } => {
                let e = entity(handle_hex)?;
                let p = match point {
                    Anchor::Origin => {
                        super::geometry::xy(position(e).ok_or("expected XY CIRCLE, ARC or INSERT")?)
                    }
                    Anchor::Start => super::geometry::line(e)?.p0,
                    Anchor::End => super::geometry::line(e)?.p1,
                };
                let error = (p.x - expected[0]).hypot(p.y - expected[1]);
                if !tolerance.is_finite()
                    || *tolerance < 0.
                    || !error.is_finite()
                    || error > *tolerance
                {
                    return Err(format!(
                        "position {handle_hex}: expected {expected:?}, got [{}, {}]",
                        p.x, p.y
                    ));
                }
                return Ok(());
            }
            Self::Length {
                handle_hex,
                expected,
                tolerance,
            } => {
                let path = Path::new(entity(handle_hex)?)?;
                (
                    path.spans.iter().map(|s| s.length()).sum::<f64>(),
                    *expected,
                    *tolerance,
                )
            }
            Self::Radius {
                handle_hex,
                expected,
                tolerance,
            } => (
                radius(entity(handle_hex)?).ok_or("radius requires CIRCLE or ARC")?,
                *expected,
                *tolerance,
            ),
        };
        if !actual.is_finite()
            || !tolerance.is_finite()
            || tolerance < 0.
            || (actual - expected).abs() > tolerance
        {
            return Err(format!("expected {expected} +/- {tolerance}, got {actual}"));
        }
        Ok(())
    }
}

fn equivalent(a: &EntityType, b: &EntityType, owner: Handle) -> bool {
    writeback::same_owned(a.common(), b.common(), owner)
        && a.common().extended_data == b.common().extended_data
        && writeback::same_geometry_payload(a, b)
        && writeback::same_attributes(a, b)
}

/// The fidelity guards compare the linetype names that entities use, not the table.
fn verify_linetypes(
    working: &CadDocument,
    read: &CadDocument,
    batch: &Batch,
) -> Result<(), String> {
    let lengths = |doc: &CadDocument, name: &str| -> Option<Vec<f64>> {
        let linetype = doc.line_types.get(name)?;
        Some(linetype.elements.iter().map(|e| e.length).collect())
    };
    for name in &batch.new_linetypes {
        if lengths(read, name) != lengths(working, name) {
            return Err(format!("LOSSY_WRITE_REFUSED: linetype {name} was not saved"));
        }
    }
    Ok(())
}

/// Untouched objects have already passed the clone identity and whole-file
/// fidelity guards. Check the remaining objects against the actual readback.
/// Returns the impact JSON and its modified handles.
pub(super) fn verify(
    original: &CadDocument,
    working: &CadDocument,
    read: &CadDocument,
    batch: &Batch,
    assertions: &[Assertion],
) -> Result<(Value, BTreeSet<Handle>), String> {
    let model = layout_space::model(original).ok_or("missing Model")?;
    // The object, unless it is part of a block.
    let on_layout = |doc: &CadDocument, h: Handle| {
        doc.get_entity(h).and_then(|e| layout_space::of(doc, e))
    };
    verify_linetypes(working, read, batch)?;
    let identities = writeback::r12::Identities::new(original, read);
    super::draw_order::verify(working, read, batch)?;
    let mut modified = Vec::new();
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = BTreeSet::new();
    for &h in &batch.modified {
        let Some(before) = original.get_entity(h) else {
            continue;
        };
        if layout_space::of(original, before).is_none() {
            continue;
        }
        match read.get_entity(h) {
            None => removed.push(h),
            // Format tolerances grow with absolute coordinates. They can
            // explain round-trip noise on a net no-op, not erase a real edit.
            Some(after) if before == after => continue,
            Some(after) if working.get_entity(h) == Some(before) && equivalent(before, after, identities.block(before.common().owner_handle)) => {
                continue;
            }
            Some(_) => modified.push(h),
        }
        changed.insert(h);
    }
    for h in layout_space::handles(read) {
        if original.get_entity(h).is_none() {
            added.push(h);
            changed.insert(h);
        }
    }
    for (i, assertion) in assertions.iter().enumerate() {
        assertion
            .verify(batch, read, &changed)
            .map_err(|e| format!("InvalidArgs: assertions[{i}]: {e}"))?;
    }
    let modified_set: BTreeSet<Handle> = modified.iter().copied().collect();
    let handles = |mut ids: Vec<Handle>| {
        ids.sort_unstable();
        ids.into_iter().map(hex).collect::<Vec<_>>()
    };
    let sheet = |h: Handle| {
        on_layout(read, h).or_else(|| on_layout(original, h)).filter(|space| *space != model)
    };
    let scope = if changed.iter().any(|&h| sheet(h).is_some()) {
        "top_level_layouts"
    } else {
        "top_level_model"
    };
    let details: Vec<_> = changed
        .iter()
        .take(128)
        .map(|&h| {
            let mut row = json!({"handle_hex":hex(h),"before":original.get_entity(h).map(facts),
               "after":read.get_entity(h).map(facts)});
            if let Some(space) = sheet(h) {
                row["layout"] = json!(layout_space::name(read, space));
            }
            row
        })
        .collect();
    Ok((
        json!({"scope":scope,"basis":"transaction_readback",
        "added":handles(added),"removed":handles(removed),"modified":handles(modified),
        "details_truncated":details.len()<changed.len(),"details":details}),
        modified_set,
    ))
}
