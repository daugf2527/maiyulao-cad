//! Multi-page sheet-callout hyperlink extraction (`LinkAnnotation`) and ISO 32000-2
//! Geospatial `/Measure /Subtype /GEO` payload builder for vector PDF export.

use std::collections::HashMap;
use std::path::Path;

use acadrust::CadDocument;
use krilla::annotation::{Annotation, LinkAnnotation, Target};
use krilla::destination::{Destination, XyzDestination};
use krilla::geom::{Point, Rect};
use krilla::page::Page;

use super::PdfViewport;

pub(super) const MAX_LINKS_PER_PAGE: usize = 256;

/// ISO 32000-2 §12.9 `/Measure /Subtype /GEO` metadata for a georeferenced Model-Space PDF page.
#[derive(Clone, Debug)]
pub(crate) struct PdfGeoMeasure {
    pub epsg: Option<u32>,
    pub wkt: String,
    /// WGS84 `(lat, lon)` degrees for normalized page corners `(0,0), (0,1), (1,1), (1,0)`.
    pub gpts_lat_lon: [[f64; 2]; 4],
}

/// Invert `PdfViewport::world_to_pt_f64` for normalized page coordinates `(u, v)`
/// where `(0, 0)` is bottom-left and `(1, 1)` is top-right in PDF page space.
pub(super) fn viewport_norm_to_world(vp: &PdfViewport, u: f64, v: f64) -> [f64; 2] {
    let px = u * f64::from(vp.width_pt);
    let py = (1.0 - v) * f64::from(vp.height_pt);
    let rx = (px - vp.pad) / vp.scale + vp.xmin;
    let ry = (f64::from(vp.height_pt) - vp.pad - py) / vp.scale + vp.ymin;
    if vp.do_rot {
        [rx * vp.cos_a + ry * vp.sin_a, -rx * vp.sin_a + ry * vp.cos_a]
    } else {
        [rx, ry]
    }
}

/// Compute ISO 32000-2 `/Subtype /GEO` payload when `doc` carries explicit `AcDbGeoData`.
pub(super) fn compute_page_geo_measure(
    doc: &CadDocument,
    raw_path: Option<&Path>,
    raw_layout: &str,
    vp: &PdfViewport,
) -> Option<PdfGeoMeasure> {
    if !raw_layout.eq_ignore_ascii_case("Model") || !vp.scale.is_finite() || vp.scale <= 1e-12 {
        return None;
    }
    let world_corners = [
        viewport_norm_to_world(vp, 0.0, 0.0),
        viewport_norm_to_world(vp, 0.0, 1.0),
        viewport_norm_to_world(vp, 1.0, 1.0),
        viewport_norm_to_world(vp, 1.0, 0.0),
    ];
    let (epsg, wkt, gpts_lat_lon) =
        crate::tiles::resolve_explicit_pdf_geodata(doc, raw_path, world_corners)?;
    Some(PdfGeoMeasure {
        epsg,
        wkt,
        gpts_lat_lon,
    })
}

/// Build normalized uppercase target-sheet map for multi-page `--layout all` / batch PDF exports.
pub(super) fn build_sheet_targets(labels: &[String]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    if labels.len() < 2 {
        return map;
    }
    for (idx, lbl) in labels.iter().enumerate() {
        let key = lbl.trim().to_ascii_uppercase();
        if key.len() >= 2 && key != "MODEL" {
            map.entry(key).or_insert(idx);
        }
    }
    map
}

/// Strict delimiter-tokenized lookup matching sheet callouts (e.g. `2/A-103` -> `A-103`)
/// without substring false positives (`TEXT` never matches `CONTEXT`).
pub(super) fn match_sheet_callout(
    text: &str,
    targets: &HashMap<String, usize>,
    current_page_idx: usize,
) -> Option<(usize, String)> {
    if targets.is_empty() {
        return None;
    }
    for raw_tok in text.split(|c: char| matches!(c, '/' | ' ' | '\t' | '(' | ')' | '[' | ']' | ',' | ':')) {
        let tok = raw_tok.trim();
        if tok.len() < 2 {
            continue;
        }
        let key = tok.to_ascii_uppercase();
        if let Some(&target_idx) = targets.get(&key) {
            if target_idx != current_page_idx {
                return Some((target_idx, tok.to_owned()));
            }
        }
    }
    None
}

/// Attach collected cross-sheet link annotations before `page.finish()`.
pub(super) fn attach_page_links(page: &mut Page<'_>, links: Vec<(Rect, usize, String)>) {
    for (rect, target_idx, label) in links {
        let dest = Destination::Xyz(XyzDestination::new(target_idx, Point::from_xy(0.0, 0.0)));
        let link = LinkAnnotation::new(rect, Target::Destination(dest));
        page.add_annotation(Annotation::new_link(link, Some(format!("Go to sheet {label}"))));
    }
}
