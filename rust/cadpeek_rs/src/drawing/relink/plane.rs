//! Only explicit HATCH reconnect may use a translated XY working plane.
//! A single finite elevation must be shared by every source. Dimension
//! witnesses and other non-HATCH references need their own 3D treatment.
use acadrust::{CadDocument, EntityType, Handle, Vector3};
use std::collections::BTreeSet;

pub(super) fn solve<T>(
    doc: &mut CadDocument,
    target: Handle,
    edit: impl FnOnce(&mut CadDocument) -> Result<T, String>,
) -> Result<T, String> {
    let Some(EntityType::Line(line)) = doc.get_entity(target) else {
        return Err("expected HATCH driving LINE".into());
    };
    let z = line.start.z;
    if z == 0. {
        return edit(doc);
    }
    if !z.is_finite() || line.end.z != z {
        return Err("expected a horizontal HATCH driver".into());
    }
    let mut supports = BTreeSet::from([target]);
    for &id in &line.common.reactors {
        let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
            return Err("non-HATCH reference on elevated LINE".into());
        };
        if fill.elevation != z || fill.normal != Vector3::UNIT_Z {
            return Err("HATCH and driver occupy different planes".into());
        }
        supports.extend(
            fill.paths
                .iter()
                .flat_map(|p| p.boundary_handles.iter().copied()),
        );
    }
    for &h in &supports {
        let e = doc.get_entity(h).ok_or("missing elevated HATCH source")?;
        let planar = match e {
            EntityType::Line(l) => l.normal == Vector3::UNIT_Z && l.start.z == z && l.end.z == z,
            EntityType::LwPolyline(p) => p.normal == Vector3::UNIT_Z && p.elevation == z,
            _ => false,
        };
        if !planar || e.common().reactors.iter().any(|&id| {
            !matches!(doc.get_entity(id), Some(EntityType::Hatch(f)) if f.elevation == z && f.normal == Vector3::UNIT_Z)
        }) {
            return Err("unverified source in elevated HATCH plane".into());
        }
    }
    // Keep the original COW images and raw records for stationary supports.
    // A coordinate round trip alone would dirty all of their record images.
    let mut images = Vec::with_capacity(supports.len());
    // HATCH vertices are already OCS, including the bulge in their z slot.
    for h in supports {
        let original = doc.get_entity_arc(h).ok_or("missing HATCH source")?;
        set_z(doc, h, 0.)?;
        let projected = doc.get_entity_arc(h).ok_or("missing projection")?;
        images.push((h, original, projected));
    }
    let result = edit(doc);
    for (h, original, projected) in images {
        let current = doc.get_entity(h).ok_or("lost elevated HATCH source")?;
        if std::ptr::eq(current, projected.as_ref()) {
            doc.replace_entity_arc(h, original)
                .ok_or("lost stationary support")?;
        } else {
            set_z(doc, h, z)?;
        }
    }
    result
}

fn set_z(doc: &mut CadDocument, h: Handle, z: f64) -> Result<(), String> {
    match doc.get_entity_mut(h) {
        Some(EntityType::Line(l)) => {
            l.start.z = z;
            l.end.z = z;
        }
        Some(EntityType::LwPolyline(p)) => p.elevation = z,
        _ => return Err("lost elevated HATCH source".into()),
    }
    Ok(())
}
