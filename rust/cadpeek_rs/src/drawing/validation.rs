use acadrust::CadDocument;

pub(crate) fn verify(doc: &CadDocument, read: &CadDocument) -> Result<(), String> {
    super::parameters::verify(doc, read)?;
    if read.version != doc.version
        || read.header.insertion_units != doc.header.insertion_units
        || doc.layers.iter().any(|l| {
            read.layers.get(&l.name).is_none_or(|r| {
                r.color != l.color
                    || r.line_weight != l.line_weight
                    || !r.line_type.eq_ignore_ascii_case(&l.line_type)
                    || r.is_plottable != l.is_plottable
            })
        })
    {
        return Err("Drawing readback changed version, units or layers".into());
    }
    crate::writeback::verify_doc_settings(doc, read)?;
    for lt in doc.line_types.iter().filter(|l| !l.elements.is_empty()) {
        let saved = read.line_types.get(&lt.name).ok_or("missing line type")?;
        if lt.elements.len() != saved.elements.len()
            || lt
                .elements
                .iter()
                .zip(&saved.elements)
                .any(|(a, b)| (a.length - b.length).abs() > 1e-12 * a.length.abs())
        {
            return Err(format!("line type changed: {}", lt.name));
        }
    }
    let by_handle: std::collections::HashMap<_, _> =
        read.block_records.iter().map(|b| (b.handle, b)).collect();
    for block in doc
        .block_records
        .iter()
        .filter(|b| !b.entity_handles.is_empty())
    {
        let other = by_handle
            .get(&block.handle)
            .filter(|b| crate::writeback::same_block_identity(doc, read, block, b))
            .ok_or_else(|| format!("Missing block {}", block.name))?;
        if block.entity_handles.len() != other.entity_handles.len()
            || (block.flags.anonymous && block.entity_handles != other.entity_handles)
        {
            return Err(format!("Changed entity count in {}", block.name));
        }
        if !block.flags.anonymous {
            let near = |x: f64, y: f64| (x - y).abs() <= 1e-10 * x.abs().max(y.abs()).max(1.);
            if !near(block.base_point.x, other.base_point.x)
                || !near(block.base_point.y, other.base_point.y)
            {
                return Err(format!("Changed base_point in {}", block.name));
            }
        }
        for &h in &block.entity_handles {
            let a = doc.get_entity(h).ok_or("missing source entity")?;
            let b = read
                .get_entity(h)
                .ok_or_else(|| format!("Missing entity {h}"))?;
            fn lt(s: &str) -> &str {
                if s.is_empty() {
                    "ByLayer"
                } else {
                    s
                }
            }
            if cad_kernel::origin::saved(a.common()) != cad_kernel::origin::saved(b.common()) {
                return Err(format!("PDF origin changed at {h} in {}", block.name));
            }
            if b.common().owner_handle != other.handle
                || !a.common().layer.eq_ignore_ascii_case(&b.common().layer)
                || a.common().line_weight != b.common().line_weight
                || a.common().color != b.common().color
                || !lt(&a.common().linetype).eq_ignore_ascii_case(lt(&b.common().linetype))
                || !crate::writeback::same_entity_geometry(doc, read, a, b)
            {
                return Err(format!(
                    "Drawing readback mismatch at {h} in {}",
                    block.name
                ));
            }
        }
    }
    Ok(())
}
