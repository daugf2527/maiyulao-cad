//! Bounds for anonymous dimension graphics. Simple blocks retain the direct path.
//! A block with INSERTs needs placement, inherited layers and array handling from SceneWalker.
use super::{
    attrib_visual_corners_2d, build_layer_states, doc_style_primary_font,
    leaf_entity_bbox_mat4_scaled, mtext_visual_corners_2d_with_font, projected_line_endpoints,
    text_visual_corners_2d_with_font, EntityType, Handle, TextSource,
};
use crate::CadError;
use acadrust::entities::Dimension;
use cad_kernel::expander::{
    AttribVisit, DefaultWalkHooks, EntityVisit, SceneSink, SceneWalker, WalkControl, WalkOptions,
};
use cad_kernel::transform::Mat4;

pub(super) fn collect(
    source: TextSource<'_>,
    dim_entity: &EntityType,
    dim: &Dimension,
    children: &[Handle],
    push: &mut dyn FnMut(f64, f64),
) -> Result<(), CadError> {
    let doc = source.doc;
    let placement = cad_kernel::entity_geom::dimension::dimension_block_transform(doc, dim);
    let entities = children.iter().filter_map(|&h| doc.get_entity(h));
    if !entities.clone().any(cad_kernel::is_insert) {
        for child in entities.filter(|e| !e.common().invisible) {
            collect_leaf(source, child, placement, push)?;
        }
        return Ok(());
    }

    let layers = build_layer_states(doc);
    let cap = crate::doc_loader::walk_entity_cap();
    let mut walker = SceneWalker::new(WalkOptions {
        max_entities: cap,
        track_paths: false,
        ..WalkOptions::default()
    })
    .with_block_visit_budget(cap);
    let mut sink = Bounds {
        source,
        push,
        status: Ok(()),
    };
    let outcome = walker.walk_block(
        doc,
        dim.base().block_name.trim(),
        &layers,
        None,
        placement,
        &dim_entity.common().layer,
        (7, None),
        1,
        "DIMENSION",
        &mut DefaultWalkHooks,
        &mut sink,
    );
    sink.status?;
    if outcome.budget_exhausted {
        return Err(CadError::resource_limit(
            "DIMENSION block expansion budget exceeded",
        ));
    }
    Ok(())
}

struct Bounds<'doc, 'out> {
    source: TextSource<'doc>,
    push: &'out mut dyn FnMut(f64, f64),
    status: Result<(), CadError>,
}

impl<'a> SceneSink<'a> for Bounds<'_, '_> {
    fn on_entity(&mut self, visit: &EntityVisit<'a, '_>) -> WalkControl {
        if let Err(error) = collect_leaf(self.source, visit.entity, visit.world_mat, self.push) {
            self.status = Err(error);
            return WalkControl::Stop;
        }
        WalkControl::Continue
    }

    fn on_insert_attrib(&mut self, visit: &AttribVisit<'a, '_>) {
        if let Some(corners) = attrib_visual_corners_2d(visit.attrib, self.source.decode) {
            for (cx, cy) in corners {
                let (x, y) = visit.world_mat.apply_xy(cx, cy);
                (self.push)(x, y);
            }
        }
    }
}

fn collect_leaf(
    source: TextSource<'_>,
    be: &EntityType,
    placement: Mat4,
    push_valid: &mut dyn FnMut(f64, f64),
) -> Result<(), CadError> {
    let doc = source.doc;
    let corners = match be {
        EntityType::Text(t) => {
            let font = doc_style_primary_font(doc, &t.style);
            text_visual_corners_2d_with_font(t, source.decode, font)
        }
        EntityType::MText(m) => {
            let font = doc_style_primary_font(doc, &m.style);
            mtext_visual_corners_2d_with_font(m, source, font)?
        }
        EntityType::Line(line) => {
            if let Some([(x0, y0), (x1, y1)]) = projected_line_endpoints(line, &placement) {
                push_valid(x0, y0);
                push_valid(x1, y1);
            }
            return Ok(());
        }
        EntityType::Point(_) => {
            // Skip auxiliary DEFPOINTS markers (often placed at origin by CAD tools).
            return Ok(());
        }
        _ => {
            if let Some((x0, y0, x1, y1)) = leaf_entity_bbox_mat4_scaled(
                be,
                &placement,
                placement == Mat4::IDENTITY,
                source,
                doc.header.dim_scale,
            )? {
                // When only a box is available, keep all four corners for rotation.
                push_valid(x0, y1);
                push_valid(x1, y0);
                push_valid(x0, y0);
                push_valid(x1, y1);
            }
            return Ok(());
        }
    };
    if let Some(corners) = corners {
        for (cx, cy) in corners {
            let (x, y) = placement.apply_xy(cx, cy);
            push_valid(x, y);
        }
    }
    Ok(())
}
