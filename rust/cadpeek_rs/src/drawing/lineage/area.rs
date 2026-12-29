//! A closed set of replayable differences. Normalized inputs and the canonical
//! resolved output are persisted together with immutable output identities.
mod archive;
pub(crate) mod pdf;
mod projected;

use super::{bad, storage, CadDocument, CadError, Index};
use crate::area_evidence::{canonical_hatch_entities, RoomAreaEvidence};
use crate::drawing::{batch::Batch, build, create_verified, Drawing, MAX_DRAWING_ENTITIES};
use crate::response_envelope::MeasureRoomsBody;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;

const KEY: &str = "MAIYULAO_NET_AREAS_V1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    /// Earlier records stored only the scene coordinates of the inputs.
    #[serde(default)]
    native_inputs: bool,
    #[serde(default)]
    strip_inputs: bool,
    #[serde(default)]
    viewport_inputs: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pdf_history: Vec<pdf::Link>,
    source_doc_id: String,
    layout: String,
    degraded: bool,
    degraded_reasons: Vec<String>,
    areas: Vec<Area>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Area {
    id: usize,
    area_evidence: RoomAreaEvidence,
    outputs: Vec<String>,
}

impl Record {
    fn from_report(file: &str, report: &MeasureRoomsBody) -> Result<Self, CadError> {
        if report.truncated || report.rooms.len() != report.total || report.rooms.is_empty() {
            return Err(CadError::invalid_args(
                "net drawing needs a nonempty, unpaginated selection (use --limit 0)",
            ));
        }
        let mut record = Self {
            native_inputs: true,
            strip_inputs: true,
            viewport_inputs: true,
            pdf_history: Vec::new(),
            source_doc_id: crate::request_doc_id_or_derive(file)
                .ok_or_else(|| CadError::stale_source("missing area source snapshot"))?,
            layout: report.active_layout.clone(),
            degraded: report.degraded,
            degraded_reasons: report.degraded_reasons.clone(),
            areas: Vec::new(),
        };
        for row in &report.rooms {
            let area_evidence = RoomAreaEvidence::deserialize(&row["area_evidence"])
                .map_err(|e| bad(&format!("missing area inputs: {e}")))?;
            let id = usize::deserialize(&row["id"]).map_err(|_| bad("missing area id"))?;
            record.areas.push(Area {
                id,
                area_evidence,
                outputs: Vec::new(),
            });
        }
        projected::bind(file, &mut record)?;
        crate::cache_version::verify_file_snapshot_version_typed(
            std::path::Path::new(file),
            Some(&record.source_doc_id),
        )?;
        Ok(record)
    }

    fn reconstruct(
        &self,
        report: Option<&MeasureRoomsBody>,
    ) -> Result<(Value, Vec<Value>), CadError> {
        let mut entities = Vec::new();
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        if self.areas.is_empty() || self.source_doc_id.is_empty() {
            return Err(bad("empty area evidence"));
        }
        for (i, item) in self.areas.iter().enumerate() {
            let ev = &item.area_evidence;
            if !seen.insert(item.id)
                || ev.doc_id.as_deref() != Some(&self.source_doc_id)
                || ev.layout != self.layout
                || !ev.instances_complete()
                || ev.children.len() != ev.child_sources.len()
                || ev.wall_strips.len() != ev.wall_sources.len()
                || ev.islands.len() != ev.island_sources.len()
            {
                return Err(bad("inconsistent area identity or input groups"));
            }
            let scale = ev
                .unit_to_mm
                .filter(|v| v.is_finite() && *v > 0.)
                .ok_or_else(|| {
                    CadError::invalid_args("net drawing requires calibrated units (set --unit)")
                })?;
            let edges = self.native_inputs.then(|| ev.verify_edges()).transpose()?;
            let viewport_paths_verified = self.viewport_inputs.then(|| ev.verify_viewport_inputs()).transpose()?;
            let island_owners_verified = self.native_inputs.then(|| ev.verify_island_inputs()).transpose()?;
            let strips_verified = self.strip_inputs.then(|| ev.verify_strip_inputs()).transpose()?;
            let replay_geometry = ev.replay_canonical();
            if replay_geometry != *ev.canonical() {
                return Err(CadError::stale_source(
                    "area evidence inputs no longer reproduce canonical geometry",
                ));
            }
            let geometry = ev.canonical().clone();
            let (canonical_perimeter, canonical_area) = cad_kernel::canonical_geometry_metrics(&geometry);
            let polygons = RoomAreaEvidence::overlay_polygons_from_canonical(&geometry);
            if polygons.is_empty() || !(canonical_area * scale.powi(2)).is_finite() || canonical_area <= 0.
            || !canonical_perimeter.is_finite()
            {
                return Err(bad("invalid area difference"));
            }
            if entities.len().saturating_add(polygons.len()) > MAX_DRAWING_ENTITIES {
                return Err(CadError::resource_limit("too many net area components"));
            }
            if let Some(input) = report {
                let row = input
                    .rooms
                    .get(i)
                    .ok_or_else(|| bad("missing measured area"))?;
                if row["net_polygons"] != json!(polygons) {
                    return Err(bad(&format!(
                        "canonical components differ from measured components (expected={}, actual={})",
                        json!(polygons), row["net_polygons"]
                    )));
                }
                if row["area_cad"] != json!((canonical_area * 100.).round() / 100.) {
                    return Err(bad(&format!(
                        "canonical area differs from measured area (id={}, expected={}, actual={}, components={})",
                        item.id, (canonical_area * 100.).round() / 100., row["area_cad"], polygons.len()
                    )));
                }
            } else {
                if item.outputs.len() != polygons.len() {
                    return Err(bad("area component count changed"));
                }
                rows.push(
                    json!({"id":item.id, "area_cad":canonical_area, "area_mm2":canonical_area * scale.powi(2),
                    "line_edges_verified":edges.map(|v| v.0),
                    "sampled_edges_verified":edges.map(|v| v.1),
                    "viewport_paths_verified":viewport_paths_verified,
                    "island_owners_verified":island_owners_verified,
                    "strips_verified":strips_verified,
                    "net_polygons":polygons, "area_evidence":ev, "components":[]}),
                );
            }
            entities.extend(canonical_hatch_entities(item.id, &geometry, "0", scale));
        }
        Ok((json!({"units":"mm","entities":entities}), rows))
    }

    fn attach(
        &mut self,
        doc: &mut CadDocument,
        batch: &Batch,
        report: &MeasureRoomsBody,
    ) -> Result<(), CadError> {
        let ids = Index::persisted(doc)?.ok_or_else(|| bad("missing output lineage"))?;
        for (item, room) in self.areas.iter_mut().zip(&report.rooms) {
            let polygons = room["net_polygons"]
                .as_array()
                .ok_or_else(|| bad("missing net polygons"))?;
            for i in 0..polygons.len() {
                let h = batch
                    .reference(&format!("room_{}_part_{i}", item.id))
                    .map_err(CadError::from)?;
                item.outputs.push(format!("{:032x}", ids.id(h)));
            }
        }
        archive::write(doc, self)
    }
}

/// Explicit opt-in export. A degraded selection remains degraded after reopening.
pub fn export_net_drawing(
    file: &str,
    report: &MeasureRoomsBody,
    out: &str,
) -> Result<Value, CadError> {
    let mut record = Record::from_report(file, report)?;
    let (spec, _) = record.reconstruct(Some(report))?;
    let mut receipt = create_verified(&spec, out, None, |doc, batch| {
        record.attach(doc, batch, report)
    })?;
    receipt["source_doc_id"] = json!(record.source_doc_id);
    receipt["degraded"] = json!(record.degraded);
    receipt["degraded_reasons"] = json!(record.degraded_reasons);
    receipt["areas"] = json!(record
        .areas
        .iter()
        .map(|a| json!({"id":a.id, "lineage_ids":a.outputs}))
        .collect::<Vec<_>>());
    trace("measure.net_drawing", &record);
    Ok(receipt)
}

fn trace(stage: &str, record: &Record) {
    crate::cad_trace::emit(
        stage,
        json!({
            "source_doc_id":record.source_doc_id, "areas":record.areas.len(),
            "components":record.areas.iter().map(|a|a.outputs.len()).sum::<usize>(),
            "degraded":record.degraded
        }),
    );
}

/// Verify the recorded components, not unrelated additions elsewhere in this DWG.
pub fn replay_areas(file: &str) -> Result<Value, CadError> {
    if std::path::Path::new(file)
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("pdf"))
    {
        return pdf::replay(file);
    }
    let (cached, _, version) =
        crate::doc_loader::load_versioned_doc_for_layout(file, "Model", None)?;
    let doc = &cached.doc;
    verify_record(doc, version.token(), false)
}

fn verify_record(doc: &CadDocument, version: String, pdf_page: bool) -> Result<Value, CadError> {
    let record = archive::read(doc)?;
    let ids = Index::persisted(doc)?.ok_or_else(|| bad("missing output lineage"))?;
    let (spec, mut rows) = record.reconstruct(None)?;
    let drawing = Drawing::deserialize(&spec).map_err(|e| bad(&e.to_string()))?;
    let (expected, batch) = build(drawing).map_err(CadError::from)?;
    if expected.header.insertion_units != doc.header.insertion_units {
        return Err(CadError::stale_source("net drawing units changed"));
    }
    let model = crate::drawing::layout_space::model(doc).ok_or_else(|| bad("missing Model"))?;
    let mut seen = HashSet::new();
    for (item, row) in record.areas.iter().zip(&mut rows) {
        let mut components = Vec::new();
        for (i, id) in item.outputs.iter().enumerate() {
            let h = ids.live_handle(doc, id)?;
            let expected_h = batch
                .reference(&format!("room_{}_part_{i}", item.id))
                .map_err(CadError::from)?;
            let same = expected
                .get_entity(expected_h)
                .zip(doc.get_entity(h))
                .is_some_and(|(a, b)| {
                    b.common().owner_handle == model
                        && crate::writeback::same_geometry_payload(a, b)
                });
            if !same
                || !seen.insert(h)
                || ids.id(h) != u128::from_str_radix(id, 16).map_err(|_| bad("invalid area id"))?
            {
                return Err(CadError::stale_source(format!(
                    "net area {} component {i} changed",
                    item.id
                )));
            }
            let mut component =
                json!({"component":i, "lineage_id":id, "handle_hex":format!("{:X}",h.value())});
            if let Some(link) = record.pdf_history.last() {
                let source = doc
                    .get_entity(h)
                    .and_then(|entity| cad_kernel::origin::saved(entity.common()))
                    .ok_or_else(|| CadError::stale_source("missing PDF area identity"))?;
                let instance = format!("{:032x}", source.instance);
                if source.kind != "HATCH"
                    || source.part != 0
                    || link.instances.get(seen.len() - 1) != Some(&instance)
                {
                    return Err(CadError::stale_source("PDF area instance changed"));
                }
                if pdf_page {
                    // In-memory decoding has no persistent DWG handle or drawing lineage.
                    component = json!({"component":i, "lineage_id":instance});
                }
                component["pdf_instance"] = json!(instance);
            }
            components.push(component);
        }
        row["components"] = Value::Array(components);
    }
    if record
        .pdf_history
        .iter()
        .any(|link| link.instances.len() != seen.len())
    {
        return Err(CadError::stale_source("PDF instance count changed"));
    }
    trace("measure.replay_areas", &record);
    Ok(
        json!({"ok":true,"snapshot_version":version,"source_doc_id":record.source_doc_id,
        "pdf_history":record.pdf_history,
        "source_layout":record.layout, "areas":rows, "components_verified":seen.len(),
        "degraded":record.degraded,"degraded_reasons":record.degraded_reasons}),
    )
}

pub(super) fn verify(expected: &CadDocument, saved: &CadDocument) -> Result<(), CadError> {
    if let Some(a) = storage::named_record(expected, KEY)? {
        let b = storage::named_record(saved, KEY)?.ok_or_else(|| bad("lost area evidence"))?;
        if a.handle != b.handle || a.entries != b.entries {
            return Err(bad("area evidence changed after saving"));
        }
    }
    Ok(())
}
