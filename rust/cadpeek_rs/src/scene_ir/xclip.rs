//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
#![allow(clippy::all)]
use super::*;

/// Spatial clipping boundary extracted from an AutoCAD `SpatialFilter` object.
#[derive(Debug, Clone, PartialEq)]
pub struct XClipPoly {
    /// Boundary vertices in block-definition local XY space (expanded to 4 corners for 2-pt rects).
    pub boundary_points: Vec<[f64; 2]>,
    /// True when `ACAD_XREC_ROUNDTRIP` marks an inverted (outside-kept) clip boundary.
    pub inverted: bool,
    pub front_clip: Option<f64>,
    pub back_clip: Option<f64>,
}

/// O(N) lookup table mapping `Insert` handles (and extension dictionary handles) to `XClipPoly`.
#[derive(Debug, Clone, Default)]
pub struct XClipIndex {
    pub by_insert_handle: HashMap<u64, Arc<XClipPoly>>,
    pub by_xdic_handle: HashMap<u64, Arc<XClipPoly>>,
}

/// The flat code-102 labels are not brace-delimited XRecord sections.
/// COMPARE must reproduce the live filter. Its bridge may omit most of the
/// original polygon, so recover the inner boundary from the first section.
pub(crate) fn inverted_boundary<'a>(
    sf: &'a SpatialFilter,
    xr: &acadrust::objects::XRecord,
) -> Option<std::borrow::Cow<'a, [acadrust::types::Vector2]>> {
    use acadrust::objects::{XRecordEntry, XRecordValue};
    use acadrust::types::Vector2;
    use geo::Validation;

    let points = sf.boundary_points.as_slice();
    if let [XRecordEntry { code: 70, value }] = xr.entries.as_slice() {
        let inverted = match value {
            XRecordValue::Int64(v) => *v != 0,
            XRecordValue::Bool(v) => *v,
            _ => value.as_i32()? != 0,
        };
        return inverted.then(|| points.into());
    }
    let label = |entry: &XRecordEntry, name: &str| {
        entry.code == 102 && entry.value.as_string().is_some_and(|s| s.eq_ignore_ascii_case(name))
    };
    let (head, rest) = xr.entries.split_first()?;
    if !label(head, "ACAD_INVERTEDCLIP_ROUNDTRIP") {
        return None;
    }
    let (inner, tail) = rest.split_at(rest.iter().position(|e| e.code == 102)?);
    let (compare, saved) = tail.split_first()?;
    if !label(compare, "ACAD_INVERTEDCLIP_ROUNDTRIP_COMPARE")
        || inner.len() < 2 || saved.len() != points.len()
    {
        return None;
    }
    let point = |entry: &XRecordEntry| {
        let (x, y, z) = entry.value.as_point3d()?;
        (entry.code == 10 && x.is_finite() && y.is_finite() && z == 0.)
            .then_some(Vector2::new(x, y))
    };
    if !saved.iter().zip(points).all(|(e, p)| point(e) == Some(*p)) {
        return None;
    }
    let ring = inner.iter().map(point).collect::<Option<Vec<_>>>()?;
    if ring == points || !points.contains(&ring[0]) {
        return None;
    }
    if let [a, b] = ring.as_slice() {
        if a.x == b.x || a.y == b.y {
            return None;
        }
    } else {
        let line = geo::LineString::from_iter(ring.iter().map(|p| [p.x, p.y]));
        if !geo::Polygon::new(line, vec![]).is_valid() {
            return None;
        }
    }
    Some(ring.into())
}

pub(crate) fn spatial_clip(
    doc: &CadDocument,
    root: &Dictionary,
    record: impl FnOnce(Handle) -> Option<Handle>,
) -> Option<XClipPoly> {
    let ObjectType::Dictionary(filter) = doc.objects.get(&root.get("ACAD_FILTER")?)? else {
        return None;
    };
    let ObjectType::SpatialFilter(sf) = doc.objects.get(&filter.get("SPATIAL")?)? else {
        return None;
    };
    if !sf.display_enabled || sf.boundary_points.len() < 2 {
        return None;
    }
    let inner = record(sf.handle).and_then(|h| match doc.objects.get(&h)? {
        ObjectType::XRecord(xr) => inverted_boundary(sf, xr),
        _ => None,
    });
    let points = inner.as_deref().unwrap_or(&sf.boundary_points);
    let place = |x, y| {
        let reference = sf.clip_bound_transform.transform_point(acadrust::types::Vector3::new(x, y, 0.0));
        let p = sf.inverse_block_transform.transform_point(reference);
        (p.x.is_finite() && p.y.is_finite()).then_some([p.x, p.y])
    };
    let boundary_points = if let [a, b] = points {
        // Boundary coordinates precede placement; a small nonzero span can
        // become an ordinary rectangle after applying the clip transforms.
        if ![a.x, a.y, b.x, b.y].iter().all(|v| v.is_finite())
            || a.x == b.x || a.y == b.y
        {
            return None;
        }
        let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
        let (y0, y1) = (a.y.min(b.y), a.y.max(b.y));
        vec![place(x0, y0)?, place(x1, y0)?, place(x1, y1)?, place(x0, y1)?]
    } else {
        points.iter().map(|p| place(p.x, p.y)).collect::<Option<Vec<_>>>()?
    };
    Some(XClipPoly {
        boundary_points,
        inverted: inner.is_some(),
        front_clip: sf.front_clip,
        back_clip: sf.back_clip,
    })
}

/// Resolve object handles directly, retaining only the reverse owner links missing on filters.
pub fn build_xclip_index(doc: &CadDocument) -> XClipIndex {
    let mut records = HashMap::new();
    let mut roots = Vec::new();
    for obj in crate::iter_objects_deterministic(doc) {
        let ObjectType::Dictionary(d) = obj else { continue };
        if d.get("ACAD_FILTER").is_some() {
            roots.push(d);
        }
        if !d.owner.is_null() {
            if let Some(h) = d.get("ACAD_XREC_ROUNDTRIP") {
                records.entry(d.owner).and_modify(|v| *v = None).or_insert(Some(h));
            }
        }
    }
    let mut index = XClipIndex::default();
    for root_dic in roots {
        let Some(clip) = spatial_clip(doc, root_dic, |h| records.get(&h).copied().flatten()) else {
            continue;
        };
        let clip = Arc::new(clip);
        if root_dic.owner.value() != 0 {
            index
                .by_insert_handle
                .insert(root_dic.owner.value(), clip.clone());
        }
        if root_dic.handle.value() != 0 {
            index.by_xdic_handle.insert(root_dic.handle.value(), clip);
        }
    }
    index
}

impl XClipPoly {
    /// Use the same cell placement as the geometry, including the block base point.
    pub(crate) fn placed(&self, apply: impl Fn(f64, f64) -> (f64, f64)) -> Vec<[f64; 2]> {
        self.boundary_points.iter().map(|&[x, y]| {
            let (x, y) = apply(x, y);
            [x, y]
        }).collect()
    }
}

impl XClipIndex {
    /// Look up the `XClipPoly` attached to an `Insert`, checking both handle and `xdictionary_handle`.
    pub fn get(&self, ins: &Insert) -> Option<&XClipPoly> {
        let h = ins.common.handle.value();
        if h != 0 {
            if let Some(c) = self.by_insert_handle.get(&h) {
                return Some(c);
            }
        }
        if let Some(xh) = ins.common.xdictionary_handle {
            if let Some(c) = self.by_xdic_handle.get(&xh.value()) {
                return Some(c);
            }
        }
        None
    }

    /// Transform the insert's clip polygon into WCS using `parent_mat * SceneMat2D::from_insert(ins, base_pt, 0, 0)`.
    pub fn clip_poly_wcs_with_mat(
        &self,
        ins: &Insert,
        base_pt: (f64, f64),
        parent_mat: &SceneMat2D,
    ) -> Option<(Vec<[f64; 2]>, bool)> {
        let clip = self.get(ins)?;
        let mat = parent_mat.mul(&SceneMat2D::from_insert(ins, base_pt, 0, 0));
        Some((clip.placed(|x, y| mat.apply(x, y)), clip.inverted))
    }

    /// Transform the insert's exact clip polygon (and `inverted` flag) into WCS using a raw 2D affine `[a, b, c, d, tx, ty]`.
    pub fn world_polygon_for_insert(
        &self,
        ins: &Insert,
        base_pt: (f64, f64),
        parent_mat: [f64; 6],
    ) -> Option<(Vec<[f64; 2]>, bool)> {
        let pm = SceneMat2D {
            a: parent_mat[0],
            b: parent_mat[1],
            c: parent_mat[2],
            d: parent_mat[3],
            tx: parent_mat[4],
            ty: parent_mat[5],
        };
        self.clip_poly_wcs_with_mat(ins, base_pt, &pm)
    }

    /// Single canonical point-in-clip predicate honoring both polygonal boundaries and inverted `ACAD_XREC_ROUNDTRIP`.
    #[inline]
    pub fn point_passes_poly(poly: &[[f64; 2]], inverted: bool, x: f64, y: f64) -> bool {
        ActiveClip::new(poly.to_vec(), inverted).passes(x, y)
    }

    /// Resolve a single `XClipPoly` directly from `doc` without building the full index.
    pub(crate) fn resolve_single_clip(doc: &CadDocument, ins: &Insert) -> Option<XClipPoly> {
        let ObjectType::Dictionary(root) = doc.objects.get(&ins.common.xdictionary_handle?)? else {
            return None;
        };
        spatial_clip(doc, root, |h| {
            let mut handles = doc.objects.values().filter_map(|obj| match obj {
                ObjectType::Dictionary(d) if !h.is_null() && d.owner == h => d.get("ACAD_XREC_ROUNDTRIP"),
                _ => None,
            });
            let first = handles.next()?;
            handles.next().is_none().then_some(first)
        })
    }

    /// Resolve a single clip without building the full index. The filter has no
    /// back-reference to its extension dictionary, so owner lookup requires a scan.
    pub fn clip_box_wcs_single(
        doc: &CadDocument,
        ins: &Insert,
        base_pt: (f64, f64),
    ) -> Option<[f64; 4]> {
        let clip = Self::resolve_single_clip(doc, ins)?;
        if clip.inverted {
            return None;
        }
        Self::array_clip_bounds(ins, base_pt, &clip.boundary_points)
    }

    pub(crate) fn array_clip_bounds(
        ins: &Insert,
        base_pt: (f64, f64),
        boundary: &[[f64; 2]],
    ) -> Option<[f64; 4]> {
        use rstar::Envelope;
        let base = acadrust::types::Vector3::new(base_pt.0, base_pt.1, 0.);
        let (cells, _) = cad_kernel::expand_insert_corner_cells_se3(
            ins, base, None, cad_kernel::MAX_MINSERT_DIM,
        );
        let mut points = cells.iter().flat_map(|cell| boundary.iter().map(move |&[x, y]| {
            let (u, v) = cell.mat4.apply_xy(x, y);
            (crate::coord_is_valid(u) && crate::coord_is_valid(v)).then_some([u, v])
        }));
        let first = AABB::from_point(points.next()??);
        let bounds = points.try_fold(first, |bounds, point| {
            Some(bounds.merged(&AABB::from_point(point?)))
        })?;
        let [x0, y0] = bounds.lower();
        let [x1, y1] = bounds.upper();
        Some([x0, y0, x1, y1])
    }

    /// Compute the finite WCS AABB for a non-inverted clip boundary on `ins` (respecting `base_pt`).
    /// Returns `None` when no clip exists or when the clip is inverted (unbounded exterior).
    pub fn clip_box_wcs(&self, ins: &Insert, base_pt: (f64, f64)) -> Option<[f64; 4]> {
        let clip = self.get(ins)?;
        if clip.inverted {
            return None;
        }
        Self::array_clip_bounds(ins, base_pt, &clip.boundary_points)
    }

    /// Return `true` if WCS point `(wx, wy)` passes this insert's spatial clip (or if unclipped).
    pub fn point_inside_clip(&self, ins: &Insert, base_pt: (f64, f64), wx: f64, wy: f64) -> bool {
        self.point_inside_clip_with_mat(ins, base_pt, &SceneMat2D::identity(), wx, wy)
    }

    /// Return `true` if WCS point `(wx, wy)` passes this insert's clip under `parent_mat`.
    pub fn point_inside_clip_with_mat(
        &self,
        ins: &Insert,
        base_pt: (f64, f64),
        parent_mat: &SceneMat2D,
        wx: f64,
        wy: f64,
    ) -> bool {
        let Some((poly, inverted)) = self.clip_poly_wcs_with_mat(ins, base_pt, parent_mat) else {
            return true;
        };
        ActiveClip::new(poly, inverted).passes(wx, wy)
    }

    /// Conservative polygon/AABB check: returns `false` only when `bbox` is guaranteed outside clip.
    pub fn bbox_intersects_clip_with_mat(
        &self,
        ins: &Insert,
        base_pt: (f64, f64),
        parent_mat: &SceneMat2D,
        bbox: [f64; 4],
    ) -> bool {
        let Some((poly, inverted)) = self.clip_poly_wcs_with_mat(ins, base_pt, parent_mat) else {
            return true;
        };
        ActiveClip::new(poly, inverted).passes_box(bbox)
    }

    #[cfg(test)]
    pub(crate) fn bbox_passes_poly(poly: &[[f64; 2]], inverted: bool, bbox: [f64; 4]) -> bool {
        ActiveClip::new(poly.to_vec(), inverted).passes_box(bbox)
    }
}
