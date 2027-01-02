//! Paper-space frame selection shared by CAD pruning and PDF calibration.
use crate::scene_ir::{
    extract_vp_clip_polygon_paper, is_renderable_ps_viewport,
    model_vp_cache::{ModelBBoxIndex, PaperSpaceCullBoxes, SpatialBuildConfig, SpatialOrderIndex},
    viewport_placement, ActiveClip,
};
use crate::transform::{Mat4, OrthoCamera3D};
use acadrust::{entities::Viewport, CadDocument, EntityType, Handle};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod tests;

pub(crate) struct FrameView<'a> {
    vp: &'a Viewport,
    paper: ActiveClip,
    bounds: [f64; 4],
    valid_clip: bool,
}

impl<'a> FrameView<'a> {
    pub fn new(doc: &CadDocument, vp: &'a Viewport, rotation: (f64, f64)) -> Self {
        let clip = extract_vp_clip_polygon_paper(doc, vp);
        let valid_clip = vp.clip_boundary_handle.is_null() || clip.is_some();
        let mut points = clip.unwrap_or_else(|| {
            let (x, y) = (vp.center.x, vp.center.y);
            let (w, h) = (vp.width / 2., vp.height / 2.);
            vec![
                [x - w, y - h],
                [x + w, y - h],
                [x + w, y + h],
                [x - w, y + h],
            ]
        });
        let bounds = cad_kernel::geom2d::bbox_from_points(&points).unwrap_or([f64::NAN; 4]);
        for p in &mut points {
            let (x, y) = crate::rot_xy(p[0], p[1], rotation.0, rotation.1);
            *p = [x, y];
        }
        Self {
            vp,
            paper: ActiveClip::new(points, false),
            bounds,
            valid_clip,
        }
    }

    pub fn intersects(&self, frame: [f64; 4]) -> bool {
        self.clipped_bounds(frame).is_some()
    }

    /// Paper bounds in the same rotated coordinates as the frame. Mere
    /// contact at an edge has no area to measure.
    pub fn clipped_bounds(&self, frame: [f64; 4]) -> Option<[f64; 4]> {
        let (l, b, r, t) = self.paper.clamp_box(frame.into())?;
        (l < r && b < t).then_some([l, b, r, t])
    }

    pub fn planar(&self) -> bool {
        self.valid_clip
            && self.bounds.iter().all(|x| x.is_finite())
            && !self.vp.status.perspective
            && OrthoCamera3D::from_viewport(self.vp).is_top_down
    }
}

pub(crate) struct FrameViews<'a> {
    views: Vec<FrameView<'a>>,
    model: Vec<Handle>,
    spatial: HashMap<String, SpatialOrderIndex>,
    doc: &'a CadDocument,
    default_anno: String,
}

fn annotation_scale<'a>(doc: &'a CadDocument, vp: &Viewport, default: &'a str) -> &'a str {
    doc.viewport_annotation_scale(vp.common.handle)
        .and_then(|h| doc.objects.get(&h))
        .and_then(|obj| match obj {
            acadrust::objects::ObjectType::Scale(sc) if !sc.name.trim().is_empty() => {
                Some(sc.name.as_str())
            }
            _ => None,
        })
        .unwrap_or(default)
}

impl<'a> FrameViews<'a> {
    pub fn build(
        doc: &'a CadDocument,
        entities: &[&'a EntityType],
        layers: &HashMap<String, crate::LayerState>,
        rotation: (f64, f64),
    ) -> Option<Self> {
        let views: Vec<_> = entities
            .iter()
            .filter_map(|e| match e {
                EntityType::Viewport(v) if is_renderable_ps_viewport(v) => {
                    Some(FrameView::new(doc, v, rotation))
                }
                _ => None,
            })
            .collect();
        if views.is_empty() {
            return None;
        }
        let ents: Vec<_> = doc
            .block_records
            .get("*Model_Space")
            .into_iter()
            .flat_map(|br| &br.entity_handles)
            .filter_map(|h| doc.get_entity(*h))
            .collect();
        let model = ents.iter().map(|e| e.common().handle).collect();
        let anno = cad_enablers::document_annotation_scale(doc).name;

        let xrefs = doc
            .block_records
            .iter()
            .filter(|br| br.flags.is_xref || !br.xref_path.is_empty())
            .map(|br| br.name.to_ascii_lowercase())
            .collect();
        let mut spatial = HashMap::new();
        for view in &views {
            let name = annotation_scale(doc, view.vp, &anno);
            spatial.entry(name.to_owned()).or_insert_with(|| {
                let index = ModelBBoxIndex::build(doc, layers, name);
                SpatialOrderIndex::build_for_entities(
                    &SpatialBuildConfig {
                        doc,
                        bbox_index: &index,
                        anno_scale_name: name,
                        eval_mat: &Mat4::IDENTITY,
                        xref_names_lower: Some(&xrefs),
                    },
                    ents.iter().copied(),
                )
            });
        }
        Some(Self {
            views,
            model,
            spatial,
            doc,
            default_anno: anno,
        })
    }

    pub fn select(&self, frame: [f64; 4]) -> Result<Dependencies<'a>, crate::CadError> {
        let mut deps = Dependencies::default();
        for view in self.views.iter().filter(|v| v.intersects(frame)) {
            let vp = view.vp;
            let unsupported = || {
                crate::CadError::runtime(format!(
                    "Cannot isolate model geometry for viewport {:X}",
                    vp.common.handle.value()
                ))
            };
            if !view.planar() {
                return Err(unsupported());
            }
            let hits = self
                .spatial
                .get(annotation_scale(self.doc, vp, &self.default_anno))
                .ok_or_else(unsupported)?
                .query_handles_for_viewport(
                    &self.model,
                    &viewport_placement(vp),
                    &PaperSpaceCullBoxes::single(view.bounds),
                )
                .ok_or_else(unsupported)?;
            crate::cad_trace!("frames.viewport", "viewport" => vp.common.handle.value(),
                "model_candidates" => hits.len(), "model_entities" => self.model.len());
            deps.model.extend(hits);
            deps.views.push(vp);
        }
        Ok(deps)
    }
}

#[derive(Default)]
pub(crate) struct Dependencies<'a> {
    views: Vec<&'a Viewport>,
    model: HashSet<Handle>,
}

impl Dependencies<'_> {
    pub fn retain(&self, keep: &mut HashSet<Handle>) {
        keep.extend(&self.model);
        for vp in &self.views {
            keep.insert(vp.common.handle);
            if !vp.clip_boundary_handle.is_null() {
                keep.insert(vp.clip_boundary_handle);
            }
        }
    }

    pub fn verify(
        &self,
        source: &CadDocument,
        doc: &CadDocument,
        paper: Handle,
    ) -> Result<(), crate::CadError> {
        if self.views.is_empty() {
            return Ok(());
        }
        let sheet = doc
            .block_records
            .iter()
            .find(|br| br.handle == paper)
            .ok_or_else(|| crate::CadError::runtime("Split CAD lost paper space"))?;
        for vp in &self.views {
            let h = vp.common.handle;
            let Some(EntityType::Viewport(saved)) = doc.get_entity(h) else {
                return Err(crate::CadError::runtime(format!(
                    "Split CAD lost viewport {:X}",
                    h.value()
                )));
            };
            if !sheet.entity_handles.contains(&h)
                || !is_renderable_ps_viewport(saved)
                || saved.clip_boundary_handle != vp.clip_boundary_handle
                || saved.status.non_rectangular_clipping != vp.status.non_rectangular_clipping
                || (!vp.clip_boundary_handle.is_null()
                    && (!sheet.entity_handles.contains(&vp.clip_boundary_handle)
                        || !same_dependency(source, doc, vp.clip_boundary_handle)
                        || extract_vp_clip_polygon_paper(doc, saved).is_none()))
                || !crate::writeback::same_viewport_projection(vp, saved)
            {
                return Err(crate::CadError::lossy_write_refused(format!(
                    "Split CAD changed viewport {:X}",
                    h.value()
                )));
            }
        }
        let saved: HashSet<_> = doc
            .block_records
            .get("*Model_Space")
            .into_iter()
            .flat_map(|br| br.entity_handles.iter().copied())
            .collect();
        // `model` is a hash set: report the lowest failing handle so the
        // refusal names the same entity on every run.
        if let Some(h) = self
            .model
            .iter()
            .filter(|h| !saved.contains(h) || !same_dependency(source, doc, **h))
            .min_by_key(|h| h.value())
        {
            return Err(crate::CadError::lossy_write_refused(format!(
                "Split CAD lost or changed model entity {:X}",
                h.value()
            )));
        }
        Ok(())
    }
}

/// Check the source drawing, not the already-pruned copy. The correct handle
/// alone cannot establish that a curve or a label survived the split.
fn same_dependency(source: &CadDocument, saved: &CadDocument, h: Handle) -> bool {
    let (Some(a), Some(b)) = (source.get_entity(h), saved.get_entity(h)) else {
        return false;
    };
    a.common().layer.eq_ignore_ascii_case(&b.common().layer)
        && a.common().invisible == b.common().invisible
        && crate::writeback::same_entity_geometry(source, saved, a, b)
}
