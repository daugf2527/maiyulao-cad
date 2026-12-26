use super::{
    batch::Batch,
    entities::{add_item, block_record, point, positive, valid_name},
    schema::{Drawing, Item, Shape},
};
use acadrust::{tables::TextStyle, CadDocument, Color, DxfVersion, Layer, Vector2};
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
    let mut doc =
        init_created_doc(d.version.as_deref(), &d.units).map_err(|e| e.message().to_owned())?;
    if let Some(mode) = d.point_display_mode {
        if !matches!(mode, 0..=4 | 32..=36 | 64..=68 | 96..=100) {
            return Err("invalid point_display_mode ($PDMODE)".into());
        }
        doc.header.point_display_mode = mode;
    }
    if let Some(size) = d.point_display_size {
        if !size.is_finite() {
            return Err("point_display_size ($PDSIZE) must be finite".into());
        }
        doc.header.point_display_size = size;
    }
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
    if (d.entities.is_empty() && d.operations.is_empty())
        || d.operations.len() > 1024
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
    {
        let h = d.dimension_height.unwrap_or_else(|| {
            // Choose a legible default relative to the shortest dimension in the requested units.
            d.entities
                .iter()
                .filter_map(|item| {
                    if item["type"] != "dimension" {
                        return None;
                    }
                    let fx = item["from"][0].as_f64()?;
                    let fy = item["from"][1].as_f64()?;
                    let tx = item["to"][0].as_f64()?;
                    let ty = item["to"][1].as_f64()?;
                    let span = if !item["axis"].is_null() {
                        if item["axis"] == "y" {
                            (fy - ty).abs()
                        } else {
                            (fx - tx).abs()
                        }
                    } else if let Some(deg) = item["rotation_deg"].as_f64() {
                        let rad = deg.to_radians();
                        ((tx - fx) * rad.cos() + (ty - fy) * rad.sin()).abs()
                    } else {
                        return None;
                    };
                    (span > 0.).then_some(span / 24.)
                })
                .reduce(f64::min)
                .unwrap_or(2.5)
        });
        let style = doc
            .dim_styles
            .get_mut("Standard")
            .ok_or("missing Standard dimension style")?;
        style.dimtxt = positive(h, "dimension_height")?;
        style.dimzin = 10;
        style.dimdec = 3;
        style.dimadec = style.dimdec;
        style.dimasz = h * 0.7;
        style.dimexe = h * 0.5;
        style.dimexo = h * 0.25;
        style.dimgap = 0.;
    }
    super::dimensions::styles(&mut doc, d.dimension_styles)?;
    let mut batch = Batch::new();
    super::properties::linetypes(&mut doc, d.linetypes)?;
    for layer in d.layers {
        if !valid_name(&layer.name) || doc.layers.contains(&layer.name) || layer.color == 0 {
            return Err(format!(
                "invalid or duplicate layer '{}' (color must be 1..255)",
                layer.name
            ));
        }
        let mut l = Layer::with_color(layer.name, Color::from_index(layer.color.into()));
        if let Some(w) = layer.lineweight {
            l.line_weight = w.native()?;
        }
        if let Some(name) = layer.linetype {
            l.line_type = super::properties::line_type(&doc, &name)?;
        }
        if let Some(plot) = layer.plot {
            l.is_plottable = plot;
        }
        l.handle = doc.allocate_handle();
        doc.layers.add(l).map_err(|e| e.to_string())?;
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
            add_item(&mut doc, item, Some(owner), dim)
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
    let mut standard_font_set = false;
    if let Some(style) = doc.text_styles.get_mut("Standard") {
        if let Some(ref f) = d.font_file {
            let trimmed = f.trim();
            if trimmed.is_empty() {
                return Err("font_file must not be empty".into());
            }
            style.font_file = trimmed.into();
            standard_font_set = true;
        }
        if let Some(ref bf) = d.bigfont_file {
            style.big_font_file = bf.trim().into();
            standard_font_set = true;
        }
    }
    for ts in d.text_styles {
        let name = ts.name.trim().to_string();
        if !valid_name(&name) {
            return Err(format!("invalid text style name '{name}'"));
        }
        if let Some(wf) = ts.width_factor {
            positive(wf, "text style width_factor")?;
        }
        let is_standard = name.eq_ignore_ascii_case("Standard");
        if let Some(existing) = doc.text_styles.get_mut(&name) {
            if let Some(ref f) = ts.font_file {
                let trimmed = f.trim();
                if trimmed.is_empty() {
                    return Err(format!("text style '{name}': font_file must not be empty"));
                }
                existing.font_file = trimmed.into();
                if is_standard {
                    standard_font_set = true;
                }
            }
            if let Some(ref bf) = ts.bigfont_file {
                existing.big_font_file = bf.trim().into();
                if is_standard {
                    standard_font_set = true;
                }
            }
            if let Some(wf) = ts.width_factor {
                existing.width_factor = wf;
            }
        } else {
            let mut style = TextStyle::new(&name);
            if let Some(ref f) = ts.font_file {
                let trimmed = f.trim();
                if trimmed.is_empty() {
                    return Err(format!("text style '{name}': font_file must not be empty"));
                }
                style.font_file = trimmed.into();
            }
            if let Some(ref bf) = ts.bigfont_file {
                style.big_font_file = bf.trim().into();
            }
            if let Some(wf) = ts.width_factor {
                style.width_factor = wf;
            }
            doc.text_styles
                .add(style)
                .map_err(|e| format!("text style '{name}': {e}"))?;
        }
    }
    if !standard_font_set {
        if let Some(style) = doc.text_styles.get_mut("Standard") {
            style.font_file = "simplex.shx".into();
            style.big_font_file = "gbcbig.shx".into();
        }
    }
    let [x0, y0, x1, y1] = model_extents(&doc)?;
    if let Some(view) = doc.vports.get_mut("*Active") {
        view.view_center = Vector2::new(x0 * 0.5 + x1 * 0.5, y0 * 0.5 + y1 * 0.5);
        let span = (x1 - x0).max(y1 - y0);
        // Keep the default view height when all native points coincide.
        if span > 0. {
            view.view_height = span * 1.12;
        }
    }
    doc.header.model_space_extents_min = point([x0, y0]);
    doc.header.model_space_extents_max = point([x1, y1]);
    if let Some(frame_mode) = d.wipeout_frame {
        doc.set_wipeout_frame(frame_mode);
    }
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
