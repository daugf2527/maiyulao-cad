//! Read-only, dimension-seeded matching. A proposal is not an edit: it must
//! survive the ordinary bind checks and be submitted with this snapshot.
use super::{
    batch::{handle, hex, Batch},
    parameters,
    path::Path,
    geometry::{coords, xy},
};
use acadrust::{CadDocument, EntityType, Handle};
use kurbo::{Point, Vec2};
use serde_json::{json, Value};
use std::collections::HashSet;

pub fn suggest_links(file: &str, key: &str, layout: &str, filters: bool) -> Result<Value, String> {
    if filters
        || !["auto", "model"]
            .iter()
            .any(|s| layout.eq_ignore_ascii_case(s))
    {
        return Err("InvalidArgs: suggest_links requires Model without query filters".into());
    }
    let h = handle(key).map_err(|e| format!("InvalidArgs: {e}"))?;
    let (cached, _, version) = crate::doc_loader::load_versioned_doc(file, None)?;
    let doc = &cached.doc;
    let probe = &cached.probe;
    if probe.skipped_records
        + probe.invalid_entities
        + probe.unknown_entities
        + probe.recovered_errors
        != 0
        || doc
            .block_records
            .iter()
            .any(crate::fidelity_ext::is_xref_block)
    {
        return Err("InvalidArgs: link suggestions require a complete standalone drawing".into());
    }
    let dim = parameters::driver(doc, h).map_err(|e| format!("InvalidArgs: {e}"))?;
    let mut result = json!({"ok":true,"snapshot_version":version.token(),"handle_hex":hex(h),
        "layout":"Model","value":dim.measurement(),"status":"incomplete","proposal":null,"evidence":[]});
    if dim
        .base
        .common
        .extended_data
        .get_record(parameters::APP)
        .is_some()
    {
        parameters::check(doc)?;
        result["status"] = json!("already_bound");
    } else if let Some(bind) = match_geometry(doc, h, &mut result)? {
        // Validate ownership, private dimension graphics and conflicts on a
        // copy-on-write image. No writeback path is invoked from query.
        let estimate = crate::doc_loader::estimate_doc_bytes_for_doc(probe.file_size_bytes, doc);
        let _budget = crate::memory_budget::reserve("link preview", estimate)?;
        let mut preview = (**doc).clone();
        let mut batch = Batch::new();
        let checked = batch.run(&mut preview, vec![bind.clone()], true).and_then(|_| {
            let empty = std::collections::HashSet::new();
            crate::writeback::check_references(doc, &batch.deleted, &batch.modified, &empty)
                .map_err(String::from)
        });
        match checked {
            Ok(()) => {
                result["status"] = json!("review_required");
                result["proposal"] =
                    json!({"snapshot_version":version.token(),"operations":[bind]});
            }
            Err(reason) => {
                result["status"] = json!("blocked");
                result["reason"] = json!(reason);
            }
        }
    }
    crate::verify_file_snapshot_version(std::path::Path::new(file), Some(&version.token()))?;
    Ok(result)
}

// Normalize distances by the measured span; orientation and model units
// are immaterial. Match all roles, never pick the closest of competing hits.
fn match_geometry(doc: &CadDocument, h: Handle, out: &mut Value) -> Result<Option<Value>, String> {
    let d = parameters::driver(doc, h)?;
    let a = xy(d.first_point);
    let b = xy(d.second_point);
    let width = d.measurement();
    let dir = if d.rotation == 0. {
        Vec2::new((b.x - a.x).signum(), 0.)
    } else {
        Vec2::new(0., (b.y - a.y).signum())
    };
    let delta = dir * width;
    let eps = width * 1e-9;
    out["witnesses"] = json!([coords(a), coords(b)]);
    out["tolerance"] = json!(eps);
    let same = |p: Point, q: Point| p.distance(q) <= eps;
    if !same(a + delta, b) {
        out["reason"] = json!("witnesses_not_axis_aligned");
        return Ok(None);
    }
    let model = doc
        .block_records
        .get("*Model_Space")
        .ok_or("missing Model")?;
    let mut evidence = vec![];
    let mut used = HashSet::new();
    macro_rules! unique {
        ($role:expr, $iter:expr) => {{
            let mut hits: Vec<_> = ($iter).take(33).collect();
            hits.sort_by_key(|(id, _)| id.value());
            let handles: Vec<_> = hits.iter().take(32).map(|(id, _)| hex(*id)).collect();
            evidence.push(json!({"role":$role, "handles":handles, "truncated":hits.len()>32}));
            if hits.len() != 1 || !used.insert(hits[0].0) {
                out["status"] = json!(if hits.is_empty() { "incomplete" } else { "ambiguous" });
                out["evidence"] = json!(evidence);
                return Ok(None);
            }
            hits[0]
        }}
    }
    let mut segments = vec![];
    let mut arcs = vec![];
    for (i, &id) in model.entity_handles.iter().enumerate() {
        if i % 2048 == 0 {
            crate::cache_version::check_cancelled()?
        }
        let e = doc.get_entity(id).ok_or("missing model member")?;
        match e {
            EntityType::Line(l) if l.start.z == 0. && l.end.z == 0. => {
                let (s, t) = (xy(l.start), xy(l.end));
                for (p, q, field) in [(s, t, "from"), (t, s, "to")] {
                    let x = (p - a).dot(dir);
                    if (x.abs() <= eps || (x - width).abs() <= eps)
                        && (p - a).dot(dir.turn_90()).abs() <= width + eps
                    {
                        if segments.len() >= 65536 {
                            return Err("InvalidArgs: too many local endpoints".into());
                        }
                        segments.push((id, p, q, field));
                    }
                }
            }
            EntityType::Arc(arc) if (arc.radius - width).abs() <= eps => {
                let c = xy(arc.center);
                if (c - a).dot(dir).abs() > eps || c.distance(a) > width + eps {
                    continue;
                }
                let Ok(path) = Path::new(e) else { continue };
                let span = path.spans[0];
                let end = if same(span.at(0.), c + delta) {
                    span.at(1.)
                } else if same(span.at(1.), c + delta) {
                    span.at(0.)
                } else {
                    continue;
                };
                if (end - c).dot(dir).abs() <= eps
                    && (span.length() / width - std::f64::consts::FRAC_PI_2).abs() < 1e-9
                {
                    arcs.push((id, (c, end)));
                    if arcs.len() > 32 {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    let (arc, (pivot, tip)) = unique!("quarter_arc", arcs.into_iter());
    out["sector"] = json!({"center":coords(pivot),"radius":width,"tip":coords(tip),"sweep_deg":90});
    let rise = pivot - a;
    if rise.hypot() <= eps || rise.dot(tip - pivot) <= 0. {
        out["reason"] = json!("arc_not_outside_transverse_pair");
        out["evidence"] = json!(evidence);
        return Ok(None);
    }
    let ends = |p: Point, q: Point| {
        segments.iter().filter_map(move |&(id, s, t, f)| {
            if same(p, s) && same(q, t) {
                Some((id, f))
            } else {
                None
            }
        })
    };
    unique!("fixed_transverse", ends(a, pivot));
    let (jamb, _) = unique!("moving_transverse", ends(b, b + rise));
    // Look up the hinge, not the free tip (which is outside the strip).
    let (leaf, hinge_field) = unique!("radial_segment", ends(pivot, tip));
    let field = if hinge_field == "from" { "to" } else { "from" };
    let mut targets = vec![
        json!({"of":hex(jamb),"field":"translate","direction":[dir.x,dir.y]}),
        json!({"of":hex(arc),"field":"radius"}),
        json!({"of":hex(leaf),"field":field,"direction":coords(Point::ORIGIN+rise.normalize())}),
    ];
    for (p, side, role) in [
        (a, -1., "fixed_near"),
        (pivot, -1., "fixed_far"),
        (b, 1., "moving_near"),
        (b + rise, 1., "moving_far"),
    ] {
        let (id, field) = unique!(
            role,
            segments.iter().filter_map(|&(id, s, t, f)| {
                (same(p, s)
                    && (t - s).dot(dir) * side > eps
                    && (t - s).dot(dir.turn_90()).abs() <= eps)
                    .then_some((id, f))
            })
        );
        if side > 0. {
            targets.push(json!({"of":hex(id),"field":field,"direction":[dir.x,dir.y]}))
        }
    }
    // A numeric label inside the swept quadrant may describe this span, but
    // geometry alone cannot identify what its tag means. Keep it opt-in.
    let normal = (tip - pivot).normalize();
    let mut optional = vec![];
    let current = width.to_string();
    for (i, &id) in model.entity_handles.iter().enumerate() {
        if i % 2048 == 0 {
            crate::cache_version::check_cancelled()?
        }
        let Some(ins) = doc.get_entity(id).and_then(cad_kernel::as_insert) else {
            continue;
        };
        for attr in &ins.attributes {
            let p = xy(attr.insertion_point) - pivot;
            if attr.value == current
                && attr.insertion_point.z == 0.
                && p.dot(dir) > eps
                && p.dot(normal) > eps
                && p.hypot() < width - eps
            {
                if optional.len() == 32 {
                    out["attributes_truncated"] = json!(true);
                    break;
                }
                optional.push(
                    json!({"block":ins.block_name,"at":coords(xy(attr.insertion_point)),
                    "value":attr.value,"target":{"of":hex(id),"field":"attribute","tag":attr.tag}}),
                );
            }
        }
        if out.get("attributes_truncated").is_some() {
            break;
        }
    }
    out["optional_attributes"] = json!(optional);
    out["evidence"] = json!(evidence);
    Ok(Some(
        json!({"op":"bind_parameter","handle_hex":hex(h),"parameter":"width","targets":targets}),
    ))
}
