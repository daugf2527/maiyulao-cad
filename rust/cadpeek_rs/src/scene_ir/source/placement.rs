//! Bridge native Model placements to V1 fragments. A persisted origin is a
//! reference, not proof that a returned file came from a particular PDF.
use super::{key, run_in_scene, Action, Index, Target};
use crate::{
    cache_version::verify_file_snapshot_version_typed,
    origin_index::{build, OriginIndex},
    CadError,
};
use cad_kernel::origin::PaintOrigin;
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};

fn model(layout: &str) -> Result<&'static str, CadError> {
    if layout.eq_ignore_ascii_case("Model") || layout.eq_ignore_ascii_case("auto") {
        Ok("Model")
    } else {
        Err(CadError::invalid_args(
            "PDF placement selection requires Model",
        ))
    }
}

pub(super) fn select(
    file: &str,
    layout: &str,
    rotate: bool,
    id: &str,
    action: Action<'_>,
) -> Result<Value, CadError> {
    let layout = model(layout)?;
    let index = build(file, layout, Some(id))?;
    let row = match index.instances.as_slice() {
        [] => {
            return Err(CadError::stale_source(
                "unknown PDF placement in this model",
            ))
        }
        [row] => row,
        _ => return Err(CadError::ambiguous_source("repeated PDF placement")),
    };
    let scene = crate::scene_ir::load_scene_snapshot(file, layout, rotate, None)?;
    if scene.doc_id() != Some(&index.snapshot_version) {
        return Err(CadError::input_changed(
            "drawing changed during placement lookup",
        ));
    }
    // Only traversal limits can hide a duplicate row or the target itself. A missing block
    // definition has no rows in the index or the scene, so it cannot make the match ambiguous;
    // a target that disappeared is reported below as a stale source.
    if scene.truncated || index.depth_truncated_count > 0 || index.cycle_refs_count > 0 {
        return Err(CadError::ambiguous_source("incomplete placement traversal"));
    }
    let mut hits = scene.entities.iter().filter(|e| {
        e.source_document_id == row.source_document_id
            && e.handle_hex == row.handle
            && e.insert_handle_path.as_ref() == row.insert_handle_path.as_slice()
            && e.block_path.as_ref() == row.block_path.as_slice()
    });
    let e = hits
        .next()
        .ok_or_else(|| CadError::stale_source("no native row for this placement"))?;
    if hits.next().is_some() {
        return Err(CadError::ambiguous_source(
            "multiple native rows for this placement",
        ));
    }
    let reference = key(&index.snapshot_version, &scene, e);
    let mut result = run_in_scene(
        file,
        &scene,
        e.handle,
        Target::Reference(&reference),
        action,
    )?;
    result["entity"]["instance"] = json!(row.instance);
    result["entity"]["lineage_id"] = json!(row.lineage_id);
    Ok(result)
}

#[derive(Serialize)]
pub struct OriginReport {
    ok: bool,
    #[serde(flatten)]
    index: OriginIndex,
    #[serde(skip_serializing_if = "Option::is_none")]
    returned: Option<Returned>,
}

#[derive(Serialize)]
struct Returned {
    snapshot_version: String,
    scanned: usize,
    unmarked: usize,
    matched: usize,
    nested: usize,
    outputs: Vec<Output>,
}

#[derive(Serialize)]
struct Output {
    handle: String,
    lineage_id: String,
    origin: PaintOrigin,
    status: &'static str,
}

pub fn origin_report(
    file: &str,
    layout: &str,
    source: Option<&str>,
    returned: Option<&str>,
    expected: Option<&str>,
) -> Result<OriginReport, CadError> {
    let source = source.map(|s| s.strip_prefix("instance:").unwrap_or(s));
    let index = build(file, model(layout)?, source)?;
    if let Some(version) = expected {
        verify_file_snapshot_version_typed(Path::new(file), Some(version))?;
    }
    let returned = returned
        .map(|copy| compare(&index, copy, source))
        .transpose()?;
    verify_file_snapshot_version_typed(Path::new(file), Some(&index.snapshot_version))?;
    if crate::cad_trace::is_enabled() {
        for row in &index.instances {
            row.trace("query.placement");
        }
    }
    Ok(OriginReport {
        ok: true,
        index,
        returned,
    })
}

fn compare(index: &OriginIndex, file: &str, filter: Option<&str>) -> Result<Returned, CadError> {
    if !Path::new(file)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("dwg") || s.eq_ignore_ascii_case("dxf"))
    {
        return Err(CadError::invalid_args("returned file must be DWG or DXF"));
    }
    let (copy, _, version) = crate::doc_loader::load_versioned_doc(file, None)?;
    let ids = Index::for_read(&copy.doc, version)?;
    let mut unique = HashMap::new();
    for row in &index.instances {
        unique
            .entry(row.instance.as_str())
            .and_modify(|v| *v = None)
            .or_insert(Some(row));
    }
    let mut result = Returned {
        snapshot_version: version.token(),
        scanned: 0,
        unmarked: 0,
        matched: 0,
        nested: 0,
        outputs: vec![],
    };
    for e in copy.doc.model_space_entities() {
        crate::cache_version::check_cancelled_typed()?;
        result.scanned += 1;
        let mut origins = ids.pdf_origins(e.common()).peekable();
        if origins.peek().is_none() {
            result.unmarked += 1;
            continue;
        }
        for origin in origins {
            let instance = format!("{:032x}", origin.instance);
            if filter.is_some_and(|id| !id.eq_ignore_ascii_case(&instance)) {
                continue;
            }
            let status = match unique.get(instance.as_str()) {
                None => "unknown_instance",
                Some(None) => "ambiguous_instance",
                Some(Some(row)) if row.kind != origin.kind => "kind_mismatch",
                Some(Some(row)) if origin.part as usize >= row.part_count => "invalid_part",
                Some(Some(row)) => {
                    result.matched += 1;
                    result.nested += usize::from(!row.placements.is_empty());
                    "matched"
                }
            };
            let h = e.common().handle;
            let output = Output {
                handle: format!("{:X}", h.value()),
                lineage_id: format!("{:032x}", ids.id(h)),
                origin,
                status,
            };
            if crate::cad_trace::is_enabled() {
                crate::cad_trace::emit_entity(
                    "query.returned",
                    &instance,
                    json!({
                        "part":origin.part,"handle":output.handle,"lineage_id":output.lineage_id,"role":status
                    }),
                );
            }
            result.outputs.push(output);
        }
    }
    verify_file_snapshot_version_typed(Path::new(file), Some(&result.snapshot_version))?;
    Ok(result)
}
