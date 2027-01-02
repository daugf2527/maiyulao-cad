use super::{
    batch::Batch,
    entities::{block_record, point, valid_name},
    schema::{Drawing, Item, Shape},
    settings,
};
use acadrust::types::DxfVersion;
use acadrust::CadDocument;
use std::collections::{HashMap, HashSet};

pub(crate) fn parse_target_dwg_version(raw: Option<&str>) -> Result<DxfVersion, crate::CadError> {
    let Some(raw_str) = raw else {
        return Ok(DxfVersion::AC1027);
    };
    let norm = raw_str.trim().to_ascii_uppercase();
    if norm.is_empty() {
        return Ok(DxfVersion::AC1027);
    }
    match norm.as_str() {
        "AC1032" | "2018" | "R2018" => Ok(DxfVersion::AC1032),
        "AC1027" | "2013" | "R2013" => Ok(DxfVersion::AC1027),
        "AC1024" | "2010" | "R2010" => Ok(DxfVersion::AC1024),
        "AC1021" | "2007" | "R2007" => Ok(DxfVersion::AC1021),
        _ => Err(crate::CadError::invalid_args(format!(
            "version must be AC1021 (2007), AC1024 (2010), AC1027 (2013), or AC1032 (2018) (got '{raw_str}')"
        ))),
    }
}

pub(crate) fn format_dwg_version(v: DxfVersion) -> &'static str {
    match v {
        DxfVersion::AC1032 => "AC1032",
        DxfVersion::AC1027 => "AC1027",
        DxfVersion::AC1024 => "AC1024",
        DxfVersion::AC1021 => "AC1021",
        DxfVersion::AC1018 => "AC1018",
        DxfVersion::AC1015 => "AC1015",
        DxfVersion::AC1014 => "AC1014",
        DxfVersion::AC1012 => "AC1012",
        _ => "UNKNOWN",
    }
}

pub(crate) fn init_created_doc(
    version: Option<&str>,
    units: &str,
) -> Result<CadDocument, crate::CadError> {
    let target_version = parse_target_dwg_version(version)?;
    let mut doc = CadDocument::with_version(target_version);
    doc.header.insertion_units = match units {
        "mm" => 4,
        "cm" => 5,
        "m" => 6,
        "in" => 1,
        "ft" => 2,
        _ => return Err(crate::CadError::invalid_args("units must be mm, cm, m, in or ft")),
    };
    doc.header.measurement = i16::from(!matches!(units, "in" | "ft"));
    if doc.header.measurement == 0 && doc.header.template_description.is_empty() {
        doc.header.template_description = "Imperial".to_owned();
    }
    Ok(doc)
}

pub(super) fn build(mut d: Drawing) -> Result<(CadDocument, Batch), String> {
    d.entities.iter_mut().for_each(super::field_aliases::normalize);
    // `add` operations are objects too; the default dimension height reads their raw fields.
    d.operations.iter_mut().for_each(super::field_aliases::normalize);
    let mut doc = settings::new_document(
        d.version.as_deref(),
        &d.units,
        d.point_display_mode,
        d.point_display_size,
    )
    .map_err(|e| e.message().to_owned())?;
    if let Some(frame_mode) = d.wipeout_frame {
        if !matches!(frame_mode, 0..=2) {
            return Err("wipeout_frame must be 0 (hidden), 1 (show & plot), or 2 (show only)".into());
        }
        doc.set_wipeout_frame(frame_mode);
    }
    if d.dimension_styles.len() > 128
        || d.text_styles.len() > 128
        || d.layouts.len() > 64
        || d.layouts.iter().map(|s| s.viewports.len()).sum::<usize>() > 256
    {
        return Err("maximum 128 dimension/text styles, 64 layouts and 256 viewports".into());
    }
    // An `add` operation is an object and counts with the entities below; only edits count
    // toward the 1024 operations. `Drawing.toSpec()` lists an object written after an edit as an
    // `add` operation (#1349).
    let edits = d
        .operations
        .iter()
        .filter(|op| op.get("op").and_then(serde_json::Value::as_str) != Some("add"))
        .count();
    if (d.entities.is_empty() && d.operations.is_empty())
        || edits > 1024
        || d.blocks.len() > 1024
        || d.layers.len() > 1024
        || d.entities.len()
            + d.operations.len()
            + d.blocks.iter().map(|b| b.entities.len()).sum::<usize>()
            > super::MAX_DRAWING_ENTITIES
    {
        return Err(format!(
            "need at least one model entity, max {} entities, 1024 blocks and 1024 layers",
            super::MAX_DRAWING_ENTITIES
        ));
    }
    let height = d.dimension_height.unwrap_or_else(|| {
        settings::infer_dimension_height(d.entities.iter().chain(settings::add_operations(&d.operations)))
    });
    settings::set_dimension_height(&mut doc, height).map_err(|e| e.message().to_owned())?;
    settings::apply_text_styles(
        &mut doc,
        d.font_file.as_deref(),
        d.bigfont_file.as_deref(),
        d.text_styles,
    )
    .map_err(|e| e.message().to_owned())?;
    super::dimensions::styles(&mut doc, d.dimension_styles)?;
    let mut batch = Batch::new();
    super::properties::linetypes(&mut doc, d.linetypes)?;
    for layer in d.layers {
        if !valid_name(&layer.name)
            || doc.layers.contains(&layer.name)
            || (layer.rgb.is_none() && layer.color == 0)
        {
            return Err(format!(
                "invalid or duplicate layer '{}' (color must be 1..255 or rgb [r, g, b])",
                layer.name
            ));
        }
        settings::add_layer(&mut doc, layer).map_err(|e| e.message().to_owned())?;
    }
    let mut depths = HashMap::<String, usize>::new();
    for block in d.blocks {
        if !valid_name(&block.name)
            || doc.block_records.contains(&block.name)
            || block.entities.is_empty()
        {
            return Err(format!("invalid, empty or duplicate block {}", block.name));
        }
        let owner = block_record(&mut doc, &block.name, false)?;
        if let Some(bp) = block.base_point {
            if !bp[0].is_finite() || !bp[1].is_finite() {
                return Err(format!("block {} base_point must be finite", block.name));
            }
            doc.block_records
                .get_mut(&block.name)
                .ok_or("missing block")?
                .base_point = point(bp);
        }
        let mut tags = HashSet::new();
        let mut depth = 1;
        let mut cost = 0usize;
        for item in &block.entities {
            if let Shape::Attdef { tag, .. } = &item.shape {
                if !tags.insert(tag.to_uppercase()) {
                    return Err(format!("duplicate attribute tag {tag}"));
                }
            }
            // Only finished definitions may be referenced. This bounds the
            // expansion before publication and makes cycles impossible.
            let units = if let Shape::Insert { block: child, .. } = &item.shape {
                let key = child.to_lowercase();
                let child_depth = depths
                    .get(&key)
                    .ok_or_else(|| format!("expected earlier block definition {child}"))?;
                depth = depth.max(1 + child_depth);
                batch.costs[&key].saturating_add(1)
            } else {
                weight(item)
            };
            cost = cost.saturating_add(units);
            if cost > 500_000 || depth > crate::MAX_BLOCK_DEPTH {
                return Err("nested block exceeds geometry budget or depth".into());
            }
        }
        if !tags.is_empty() {
            doc.block_records
                .get_mut(&block.name)
                .ok_or("missing block")?
                .flags
                .has_attributes = true;
        }
        for (i, item) in block.entities.into_iter().enumerate() {
            let dim = if matches!(item.shape, Shape::Dimension { .. }) {
                batch.dimension_index(&doc)?
            } else {
                0
            };
            super::center_mark::add_items(&mut doc, item, Some(owner), dim)
                .map_err(|e| format!("block {} entities[{i}]: {e}", block.name))?;
        }
        depths.insert(block.name.to_lowercase(), depth);
        batch.costs.insert(block.name.to_lowercase(), cost);
    }
    for (i, item) in d.entities.into_iter().enumerate() {
        crate::cache_version::check_cancelled()?;
        batch
            .add(&mut doc, item, i)
            .map_err(|e| format!("entities[{i}]: {e}"))?;
    }
    batch.run(&mut doc, d.operations, false)?;
    let extents = model_extents(&doc)?;
    settings::apply_model_view(&mut doc, extents, d.wipeout_frame);
    super::layouts::create(&mut doc, d.layouts)?;
    Ok((doc, batch))
}

pub(super) fn weight(item: &Item) -> usize {
    match &item.shape {
        Shape::Polyline { points, .. }
        | Shape::Leader { points, .. }
        | Shape::Wipeout { points, .. } => points.len(),
        Shape::Multileader { points, value, .. } => points.len() * 3 + value.len(),
        Shape::Table { cells, .. } => cells.iter().flatten().map(|s| s.len() + 2).sum(),
        Shape::Dimension { .. } => 10,
        Shape::CenterMark { .. } => super::center_mark::MAX_LINES,
        Shape::Spline {
            control_points,
            fit_points,
            ..
        } => {
            control_points.as_ref().map_or(0, Vec::len).saturating_mul(8)
                + fit_points.as_ref().map_or(0, Vec::len).saturating_mul(24)
        }
        Shape::Hatch {
            points,
            holes,
            edges,
            hole_edges,
            ..
        } => {
            points.as_ref().map_or(0, Vec::len)
                + holes.iter().map(Vec::len).sum::<usize>()
                + edges.as_ref().map_or(0, Vec::len).saturating_mul(4)
                + hole_edges.iter().map(Vec::len).sum::<usize>().saturating_mul(4)
        }
        Shape::Mtext { value, .. } => value.len(),
        _ => 1,
    }
}

pub(super) fn model_extents(doc: &CadDocument) -> Result<[f64; 4], String> {
    let scene = crate::scene_ir::build_normalized_scene(doc, "Model", &[])?;
    if scene.truncated || scene.invalid_entities_skipped != 0 || scene.entities.is_empty() {
        return Err("incomplete or invalid Model geometry".into());
    }
    let [x0, y0, x1, y1] = scene
        .entities
        .iter()
        .map(|e| e.bbox)
        .reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })
        .ok_or("missing Model extents")?;
    let span = (x1 - x0).max(y1 - y0);
    // A POINT-only drawing can have valid geometry with zero XY extent.
    if !span.is_finite() || (span <= 0. && scene.entities.iter().any(|e| e.etype != "POINT")) {
        return Err("Model has no representable extent".into());
    }
    Ok([x0, y0, x1, y1])
}
