//! A one-way dependency star rooted at a linear dimension. Store explicit
//! 1005 references and witnesses in the file; never infer links by proximity.
use super::{
    attributes,
    batch::{handle, hex, Batch},
    dimensions,
    entities::{point, positive, valid_label},
    schema::Point,
    geometry::{coords, xy},
    transforms::validate,
};
use acadrust::{
    entities::{Dimension, DimensionLinear},
    tables::AppId,
    xdata::{ExtendedDataRecord as Record, XDataValue as X},
    CadDocument, EntityType, Handle, Vector3,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;

pub(crate) const APP: &str = "CADPEEK_PARAM_V1";

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    BindParameter {
        handle_hex: String,
        parameter: String,
        targets: Vec<Target>,
    },
    SetParameter {
        handle_hex: String,
        parameter: String,
        value: f64,
    },
}
#[derive(Deserialize)]
struct Target {
    of: String,
    #[serde(flatten)]
    rule: Rule,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "field", rename_all = "snake_case", deny_unknown_fields)]
enum Rule {
    From { direction: Point },
    To { direction: Point },
    Translate { direction: Point },
    Radius,
    Attribute { tag: String },
}
type Links = Vec<(Handle, Rule)>;

pub(super) fn driver(doc: &CadDocument, h: Handle) -> Result<&DimensionLinear, String> {
    let Some(EntityType::Dimension(dim)) = doc.get_entity(h) else {
        return Err("parameter requires a linear dimension".into());
    };
    let Dimension::Linear(d) = dim.as_ref() else {
        return Err("expected linear dimension".into());
    };
    if !matches!(d.base.text_override(), None | Some("<>"))
        || (d.rotation != 0. && d.rotation != std::f64::consts::FRAC_PI_2)
        || d.first_point.z != 0.
        || d.second_point.z != 0.
        || d.base.normal != Vector3::UNIT_Z
        || doc
            .block_records
            .get("*Model_Space")
            .is_none_or(|b| b.handle != d.base.common.owner_handle)
    {
        return Err("parameter requires an XY Model dimension without a text override".into());
    }
    positive(d.measurement(), "measurement")?;
    Ok(d)
}

fn record(doc: &CadDocument, h: Handle, name: &str, links: &Links) -> Result<Record, String> {
    if !valid_label(name) || name.len() > 64 || !(1..=32).contains(&links.len()) {
        return Err("expected a parameter name and 1..32 targets".into());
    }
    let d = driver(doc, h)?;
    let mut rec = Record::new(APP);
    rec.values = vec![
        X::String(name.into()),
        X::Point3D(d.first_point),
        X::Point3D(d.second_point),
        X::Real(d.rotation),
    ];
    let mut seen = HashSet::new();
    for (id, rule) in links {
        if !seen.insert(*id) {
            return Err("duplicate parameter target".into());
        }
        let e = doc.get_entity(*id).ok_or("missing parameter target")?;
        let data = serde_json::to_string(rule).map_err(|e| e.to_string())?;
        if data.len() > 120 {
            return Err("parameter rule too long".into());
        }
        let (a, b) = match (rule, e) {
            (
                Rule::From { direction } | Rule::To { direction } | Rule::Translate { direction },
                EntityType::Line(l),
            ) => {
                if *direction == [0., 0.] {
                    return Err("zero parameter direction".into());
                }
                super::geometry::line(e)?;
                (l.start, l.end)
            }
            (Rule::Radius, EntityType::Arc(a)) => {
                (a.center, Vector3::new(a.radius, a.start_angle, a.end_angle))
            }
            (Rule::Radius, EntityType::Circle(c)) => (c.center, Vector3::new(c.radius, 0., 0.)),
            (Rule::Attribute { tag }, _) => {
                let ins = cad_kernel::as_insert(e).ok_or("attribute requires INSERT")?;
                let mut attrs = ins
                    .attributes
                    .iter()
                    .filter(|a| a.tag.eq_ignore_ascii_case(tag));
                let a = attrs.next().ok_or("unknown parameter attribute")?;
                if attrs.next().is_some() || a.value != d.measurement().to_string() {
                    return Err("expected unique attribute matching dimension value".into());
                }
                (ins.insert_point, a.insertion_point)
            }
            _ => return Err("parameter field incompatible with target".into()),
        };
        if matches!(rule, Rule::Radius) && !close(b.x, d.measurement()) {
            return Err("radius does not match dimension".into());
        }
        rec.values.extend([
            X::Handle(*id),
            X::String(data),
            X::Point3D(a),
            X::Point3D(b),
        ]);
    }
    Ok(rec)
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= super::path::EPS * a.abs().max(b.abs())
}
fn same(a: &Record, b: &Record) -> bool {
    a.values.len() == b.values.len()
        && a.values.iter().zip(&b.values).all(|(x, y)| match (x, y) {
            (X::Point3D(p), X::Point3D(q)) => close(p.x, q.x) && close(p.y, q.y) && close(p.z, q.z),
            _ => x == y,
        })
}
fn load(doc: &CadDocument, h: Handle, rec: &Record) -> Result<(String, Links), String> {
    let [X::String(name), _, _, _, rest @ ..] = rec.values.as_slice() else {
        return Err("invalid parameter header".into());
    };
    let mut links = vec![];
    if rest.len() > 32 * 4 {
        return Err("too many parameter targets".into());
    }
    for chunk in rest.chunks(4) {
        let [X::Handle(id), X::String(data), _, _] = chunk else {
            return Err("invalid parameter link".into());
        };
        links.push((*id, serde_json::from_str(data).map_err(|e| e.to_string())?));
    }
    if !same(rec, &record(doc, h, name, &links)?) {
        return Err("stale parameter: linked geometry changed independently".into());
    }
    Ok((name.clone(), links))
}

pub(super) fn describe_link(doc: &CadDocument, driver: Handle, target: Handle, row: &mut Value) {
    let Some(data) = doc
        .get_entity(driver)
        .and_then(|e| e.common().extended_data.get_record(APP))
    else {
        return;
    };
    row["driver_hex"] = json!(hex(driver));
    match load(doc, driver, data) {
        Ok((name, links)) => {
            row["parameter"] = json!(name);
            if let Some((_, rule)) = links.into_iter().find(|(h, _)| *h == target) {
                row["rule"] = json!(rule);
            }
        }
        Err(error) => row["invalid_link"] = json!(error),
    }
}

pub(super) fn check(doc: &CadDocument) -> Result<(), String> {
    if !doc.app_ids.contains(APP) {
        return Ok(());
    }
    let mut owned = HashSet::new();
    for e in doc.entities() {
        for data in e
            .common()
            .extended_data
            .records()
            .iter()
            .filter(|r| r.application_name == APP)
        {
            for (h, _) in load(doc, e.common().handle, data)?.1 {
                if !owned.insert(h) {
                    return Err("conflicting parameter drivers".into());
                }
            }
        }
    }
    Ok(())
}
pub(super) fn verify(doc: &CadDocument, read: &CadDocument) -> Result<(), String> {
    if !doc.app_ids.contains(APP) {
        return Ok(());
    }
    for e in doc.entities() {
        if let Some(r) = e.common().extended_data.get_record(APP) {
            if !read.app_ids.contains(APP)
                || read
                    .get_entity(e.common().handle)
                    .and_then(|e| e.common().extended_data.get_record(APP))
                    .is_none_or(|b| !same(r, b))
            {
                return Err("parameter links lost on write".into());
            }
        }
    }
    check(read)
}

fn change(
    doc: &mut CadDocument,
    batch: &mut Batch,
    h: Handle,
    rule: &Rule,
    delta: f64,
    value: f64,
) -> Result<(), String> {
    let mut e = if let Rule::Attribute { tag } = rule {
        attributes::updated(doc, h, [(tag.clone(), value.to_string())].into())?
    } else {
        let src = doc.get_entity(h).ok_or("missing parameter target")?;
        validate(doc, src, src.as_entity().entity_type(), None)?;
        let mut e = src.clone();
        match (&mut e, rule) {
            (
                EntityType::Line(l),
                Rule::From { direction } | Rule::To { direction } | Rule::Translate { direction },
            ) => {
                let old = l.end - l.start;
                let v = point(*direction) * delta;
                if !matches!(rule, Rule::To { .. }) {
                    l.start = l.start + v
                }
                if !matches!(rule, Rule::From { .. }) {
                    l.end = l.end + v
                }
                if (l.end - l.start).dot(&old) <= 0. {
                    return Err("parameter collapses or reverses a line".into());
                }
            }
            (EntityType::Arc(a), Rule::Radius) => a.radius = value,
            (EntityType::Circle(c), Rule::Radius) => c.radius = value,
            _ => return Err("invalid parameter target".into()),
        }
        if crate::text_decode::entity_has_invalid_coords(&e) || &e == src {
            return Err("unrepresentable parameter displacement".into());
        }
        e
    };
    e.common_mut().raw_record = None;
    *doc.get_entity_mut(h).ok_or("lost parameter target")? = e;
    batch.modified.insert(h);
    Ok(())
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: Value,
) -> Result<(Value, Handle), String> {
    let cmd = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    let (op, h, name, links) = match cmd {
        Command::BindParameter {
            handle_hex,
            parameter,
            targets,
        } => {
            let h = handle(&handle_hex)?;
            let d = driver(doc, h)?;
            if !(1..=32).contains(&targets.len()) {
                return Err("expected 1..32 parameter targets".into());
            }
            if d.base.common.extended_data.get_record(APP).is_some() {
                return Err("parameter already bound".into());
            }
            let mut links = vec![];
            for t in targets {
                let target = batch.source(doc, &t.of)?.common().handle;
                let e = attributes::placement(doc, target)?;
                links.push((e.common().handle, t.rule));
            }
            // Validate the private graphics before accepting a new driver.
            dimensions::update(doc, batch, h, None, None, None, None)?;
            ("bind_parameter", h, parameter, links)
        }
        Command::SetParameter {
            handle_hex,
            parameter,
            value,
        } => {
            let h = handle(&handle_hex)?;
            let d = driver(doc, h)?;
            let data = d
                .base
                .common
                .extended_data
                .get_record(APP)
                .ok_or("no persistent parameter")?;
            let (name, links) = load(doc, h, data)?;
            if name != parameter {
                return Err("unknown parameter name".into());
            }
            let delta = positive(value, "value")? - d.measurement();
            let mut to = coords(xy(d.second_point));
            let axis = usize::from(d.rotation != 0.);
            let start = coords(xy(d.first_point))[axis];
            to[axis] = start + (to[axis] - start).signum() * value;
            for (id, rule) in &links {
                change(doc, batch, *id, rule, delta, value)?
            }
            dimensions::update(doc, batch, h, None, None, None, Some(to))?;
            if !close(driver(doc, h)?.measurement(), value) {
                return Err("unrepresentable parameter value".into());
            }
            batch.associations_updated = true;
            ("set_parameter", h, name, links)
        }
    };
    let rec = record(doc, h, &name, &links)?;
    let value = driver(doc, h)?.measurement();
    if !doc.app_ids.contains(APP) {
        let mut app = AppId::new(APP);
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).map_err(|e| e.to_string())?;
    }
    let app = doc.app_ids.get(APP).ok_or("missing parameter app")?.handle;
    let common = doc
        .get_entity_mut(h)
        .ok_or("lost parameter driver")?
        .common_mut();
    common.raw_record = None;
    common
        .extended_data
        .raw_dwg_eed
        .retain(|(id, _)| *id != app.value());
    common.extended_data.upsert_record(rec);
    batch.modified.insert(h);
    Ok((
        json!({"op":op,"handle_hex":hex(h),"parameter":name,"value":value,"result_handles":[hex(h)],
        "target_handles":links.iter().map(|(id,_)|hex(*id)).collect::<Vec<_>>()}),
        h,
    ))
}
