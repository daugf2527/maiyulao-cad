//! Bounds for anonymous dimension graphics. Simple blocks retain the direct path.
//! A block with INSERTs needs placement, inherited layers and array handling from SceneWalker.
//! The renderer draws the same block with its own walker, so it asks
//! [`dimension_graphics_budget`] first: both refuse the same drawings, neither truncates.
use super::{
    attdef_corners, attribute_corners_2d, build_layer_states, doc_style_primary_font,
    leaf_entity_bbox_mat4_scaled, DimensionOutline, mtext_visual_corners_2d_with_font, projected_line_endpoints,
    text_visual_corners_2d_with_font, EntityType, Handle, LayerState, TextSource,
};
use crate::CadError;
use acadrust::entities::Dimension;
use acadrust::CadDocument;
use cad_kernel::expander::{
    AttribVisit, DefaultWalkHooks, EntityVisit, SceneSink, SceneWalker, WalkControl, WalkOptions,
};
use cad_kernel::transform::Mat4;
use std::collections::HashMap;

/// Why a dimension whose graphics cannot be expanded within the walk budget is refused.
pub const DIMENSION_EXPANSION_LIMIT: &str = "DIMENSION block expansion budget exceeded";

/// `layers` are the caller's layer states for `source.doc` when it already holds them (the
/// effective states inside an xref); without them they are built once, and only for a block
/// that actually has INSERTs to walk. Each drawn leaf (direct or reached through an INSERT)
/// and each placed ATTRIB is appended to `out` as its own piece, so a viewport can test the
/// real strokes rather than the hull of every point (#1337).
pub(super) fn collect(
    source: TextSource<'_>,
    layers: Option<&HashMap<String, LayerState>>,
    dim_entity: &EntityType,
    dim: &Dimension,
    children: &[Handle],
    out: &mut DimensionOutline,
) -> Result<(), CadError> {
    let doc = source.doc;
    let placement = cad_kernel::entity_geom::dimension::dimension_block_transform(doc, dim);
    if !has_insert(doc, children) {
        let entities = children.iter().filter_map(|&h| doc.get_entity(h));
        for child in entities.filter(|e| !e.common().invisible) {
            collect_leaf(source, child, placement, out)?;
        }
        return Ok(());
    }
    let built;
    let layers = match layers {
        Some(layers) => layers,
        None => {
            built = build_layer_states(doc);
            &built
        }
    };
    let mut sink = Bounds {
        source,
        out,
        status: Ok(()),
    };
    let expanded = walk(doc, layers, dim_entity, dim, placement, &mut sink);
    sink.status?;
    expanded
}

/// Whether the graphics of `dim` expand completely within the walk budget the bounds use.
/// Only blocks with INSERTs are walked; a flat block has no expansion to exhaust. `layers` are
/// the caller's layer states for `doc` (a renderer already holds them), so checking many
/// dimensions never rebuilds the layer table per dimension.
pub fn dimension_graphics_budget(
    doc: &CadDocument,
    layers: &HashMap<String, LayerState>,
    dim_entity: &EntityType,
    dim: &Dimension,
) -> Result<(), CadError> {
    let Some(block) = crate::explode::dimension_graphics_block(doc, dim.base().block_name.trim())
    else {
        return Ok(());
    };
    if !has_insert(doc, &block.entity_handles) {
        return Ok(());
    }
    let placement = cad_kernel::entity_geom::dimension::dimension_block_transform(doc, dim);
    walk(doc, layers, dim_entity, dim, placement, &mut Expansion)
}

fn has_insert(doc: &CadDocument, children: &[Handle]) -> bool {
    children
        .iter()
        .filter_map(|&h| doc.get_entity(h))
        .any(cad_kernel::is_insert)
}

/// The one budget for dimension graphics: a prefix cannot stand for the whole dimension.
fn walk<'a>(
    doc: &'a CadDocument,
    layers: &HashMap<String, LayerState>,
    dim_entity: &EntityType,
    dim: &Dimension,
    placement: Mat4,
    sink: &mut dyn SceneSink<'a>,
) -> Result<(), CadError> {
    let cap = crate::doc_loader::walk_entity_cap();
    let mut walker = SceneWalker::new(WalkOptions {
        max_entities: cap,
        track_paths: false,
        ..WalkOptions::default()
    })
    .with_block_visit_budget(cap);
    let outcome = walker.walk_block(
        doc,
        dim.base().block_name.trim(),
        layers,
        None,
        placement,
        &dim_entity.common().layer,
        (7, None),
        1,
        "DIMENSION",
        &mut DefaultWalkHooks,
        sink,
    );
    if outcome.budget_exhausted || outcome.truncated {
        return Err(CadError::resource_limit(DIMENSION_EXPANSION_LIMIT));
    }
    Ok(())
}

/// Expansion only: the renderer measures nothing here.
struct Expansion;

impl<'a> SceneSink<'a> for Expansion {
    fn on_entity(&mut self, _visit: &EntityVisit<'a, '_>) -> WalkControl {
        WalkControl::Continue
    }
}

struct Bounds<'doc, 'out> {
    source: TextSource<'doc>,
    out: &'out mut DimensionOutline,
    status: Result<(), CadError>,
}

impl<'a> SceneSink<'a> for Bounds<'_, '_> {
    fn on_entity(&mut self, visit: &EntityVisit<'a, '_>) -> WalkControl {
        if let Err(error) = collect_leaf(self.source, visit.entity, visit.world_mat, self.out) {
            self.status = Err(error);
            return WalkControl::Stop;
        }
        WalkControl::Continue
    }

    /// Measured like every other placed ATTRIB (style font, then the shared layout), never by
    /// a private estimate: the walker has already applied `$ATTMODE` and layer visibility.
    fn on_insert_attrib(&mut self, visit: &AttribVisit<'a, '_>) {
        if let Some(corners) = attribute_corners_2d(visit.attrib, self.source) {
            let world = visit.world_mat;
            self.out.piece(corners.into_iter().map(|(cx, cy)| world.apply_xy(cx, cy)));
        }
    }
}

fn collect_leaf(
    source: TextSource<'_>,
    be: &EntityType,
    placement: Mat4,
    out: &mut DimensionOutline,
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
        // A member of the dimension block (direct or reached through an INSERT) has instance
        // semantics: only a visible constant default is drawn, never the tag.
        EntityType::AttributeDefinition(def) => attdef_corners(def, source, true),
        EntityType::Line(line) => {
            out.piece(projected_line_endpoints(line, &placement).into_iter().flatten());
            return Ok(());
        }
        // Skip auxiliary DEFPOINTS markers (often placed at origin by CAD tools).
        EntityType::Point(_) => return Ok(()),
        _ => {
            if let Some((x0, y0, x1, y1)) = leaf_entity_bbox_mat4_scaled(
                be,
                &placement,
                placement == Mat4::IDENTITY,
                source,
                doc.header.dim_scale,
            )? {
                // When only a box is available, keep all four corners for rotation.
                out.piece([(x0, y1), (x1, y0), (x0, y0), (x1, y1)]);
            }
            return Ok(());
        }
    };
    out.piece(corners.into_iter().flatten().map(|(cx, cy)| placement.apply_xy(cx, cy)));
    Ok(())
}
