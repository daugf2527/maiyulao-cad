//! Pages of the PDF files that a drawing attaches, read once per prepared layout.
use super::raster_vpclip::DecodedRasterImage;
use crate::fidelity_ext::{resolve_external_underlay_path, ResolvedXref};
use crate::pdf_curves::PdfCurveMode;
use crate::pdf_images::{attach_in_memory, PageImages};
use crate::pdf_ingest::{
    load_single_pdf_page_for_export_with_mode, read_page_size_mm, PdfMaterialization, PdfScaleMode,
};
use crate::{CadError, LayerState};
use acadrust::entities::{Underlay, UnderlayDisplayFlags, UnderlayType};
use acadrust::objects::{ObjectType, UnderlayDefinition};
use acadrust::types::Vector3;
use acadrust::{CadDocument, EntityType};
use cad_scene_ir::underlay::{clip_outline, page_outline};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) const MM_PER_INCH: f64 = 25.4;

/// Different pages read for one layout. The others are reported as not drawn.
const MAX_PAGES: usize = 64;

/// Decoded pixels kept for one layout, from image files and pages together.
pub(super) const MAX_TOTAL_RASTER_DECODED_BYTES: usize = 384 * 1024 * 1024;

/// A file and the number of a page in it, from 1.
pub(super) type PageKey = (PathBuf, usize);

/// The pages in use. `None` stands for one that could not be read. Missing files share the
/// default key.
pub(super) type UnderlayPages = HashMap<PageKey, Option<UnderlayPage>>;

pub(super) struct UnderlayPage {
    /// What is drawn on the page, in paper millimetres on layer `0`.
    pub(super) content: ResolvedXref,
    images: PageImages,
    size_in: [f64; 2],
    /// False if part of the page is not in `content`.
    pub(super) complete: bool,
}

impl UnderlayPage {
    /// The edge of what is shown, in the coordinates of the owner. An inverted clip boundary cuts
    /// a hole, so the page still ends at its own edge.
    pub(super) fn outline(&self, underlay: &Underlay) -> Vec<Vector3> {
        clip_outline(underlay).unwrap_or_else(|| page_outline(underlay, self.size_in))
    }
}

pub(super) fn is_on(underlay: &Underlay) -> bool {
    underlay.flags.contains(UnderlayDisplayFlags::ON)
}

fn definition<'a>(doc: &'a CadDocument, underlay: &Underlay) -> Option<&'a UnderlayDefinition> {
    match doc.objects.get(&underlay.definition_handle)? {
        ObjectType::UnderlayDefinition(definition) => Some(definition),
        _ => None,
    }
}

/// The attached file, if the rules for external references allow it.
pub(super) fn file(doc: &CadDocument, underlay: &Underlay, parent_path: &Path) -> Option<PathBuf> {
    resolve_external_underlay_path(&definition(doc, underlay)?.file_path, parent_path)
}

fn page_key(doc: &CadDocument, underlay: &Underlay, parent_path: &Path) -> Option<PageKey> {
    let raw = definition(doc, underlay)?.page_name.trim();
    let page = raw.parse::<usize>().ok().filter(|&p| p >= 1)?;
    Some((file(doc, underlay, parent_path)?, page))
}

/// The page that an underlay attaches, if it was read.
pub(super) fn find<'p, T>(
    pages: &'p HashMap<PageKey, T>,
    doc: &CadDocument,
    underlay: &Underlay,
    parent_path: &Path,
) -> Option<&'p T> {
    pages.get(&page_key(doc, underlay, parent_path)?)
}

/// Bounds of what an underlay shows, after `place`.
pub(super) fn shown_bounds(
    pages: &UnderlayPages,
    doc: &CadDocument,
    entity: &EntityType,
    parent_path: &Path,
    place: impl Fn(f64, f64) -> (f64, f64),
) -> Option<(f64, f64, f64, f64)> {
    let EntityType::Underlay(underlay) = entity else {
        return None;
    };
    let page = find(pages, doc, underlay, parent_path)?.as_ref().filter(|_| is_on(underlay))?;
    let points: Vec<[f64; 2]> =
        page.outline(underlay).iter().map(|p| place(p.x, p.y).into()).collect();
    cad_kernel::geom2d::bbox_from_points(&points).map(Into::into)
}

/// Bounds of what each underlay of `doc` shows, in the coordinates of its owner, so the blocks
/// and external references that hold a page reach its edge.
///
/// A named type, not an opaque `impl Fn`: the compiler must assume an opaque type may run a
/// destructor that still reads the pages, which would keep them borrowed until the end of the
/// scope. This one holds only shared borrows and has no destructor, so the borrow ends at its last
/// use and the prepared layout can take ownership of the pages afterwards.
#[derive(Clone, Copy)]
pub(super) struct LocalBounds<'p> {
    pages: &'p UnderlayPages,
    doc: &'p CadDocument,
    parent_path: &'p Path,
}

impl<'p> LocalBounds<'p> {
    pub(super) fn new(pages: &'p UnderlayPages, doc: &'p CadDocument, parent_path: &'p Path) -> Self {
        Self { pages, doc, parent_path }
    }

    /// What `entity` shows if it is an underlay whose page was read, else `None`.
    pub(super) fn of(&self, entity: &EntityType) -> Option<(f64, f64, f64, f64)> {
        shown_bounds(self.pages, self.doc, entity, self.parent_path, |x, y| (x, y))
    }
}

/// Images of all pages by name, and their size in bytes.
pub(super) fn images(
    pages: &UnderlayPages,
) -> (HashMap<PathBuf, Option<Arc<DecodedRasterImage>>>, usize) {
    let mut bytes = 0;
    let mut all = HashMap::new();
    for (name, image) in pages.values().flatten().flat_map(|page| &page.images) {
        if all.insert(name.clone(), Some(Arc::clone(image))).is_none() {
            bytes += image.held_bytes();
        }
    }
    (all, bytes)
}

fn load_page(
    (file, page): &PageKey,
    room: &mut usize,
    seen_images: &mut HashSet<PathBuf>,
) -> Result<UnderlayPage, CadError> {
    let loaded = load_single_pdf_page_for_export_with_mode(
        file,
        *page,
        PdfScaleMode::Paper,
        PdfCurveMode::Native,
        PdfMaterialization {
            capture_images: true,
            image_byte_budget: Some(*room),
            image_seen_keys: (!seen_images.is_empty()).then(|| Arc::new(seen_images.clone())),
            ..Default::default()
        },
    )?;
    let [width, height] = loaded.page_size_mm;
    let complete = !loaded.truncated_entities
        && loaded.skipped_raster_images == 0
        && loaded.unsupported_shadings == 0
        && loaded.unsupported_patterns == 0
        && loaded.skipped_unmapped_glyphs == 0
        && loaded.approximate_clips == 0;
    let mut doc = loaded.doc;
    let (images, all_placed) =
        attach_in_memory(&mut doc, loaded.images, &loaded.entity_stream_order, room, seen_images);
    // The page follows the layer of the underlay. Its own layers mean nothing in the drawing.
    for entity in doc.entities_mut() {
        entity.common_mut().layer = "0".to_owned();
    }
    Ok(UnderlayPage {
        content: ResolvedXref {
            block_name: String::new(),
            raw_xref_path: String::new(),
            resolved_path: file.clone(),
            is_overlay: false,
            decode_ctx: crate::decode_ctx::DocDecodeCtx::from_doc(&doc, Some(file)),
            layer_states: crate::build_layer_states(&doc),
            text_styles: crate::build_text_style_map(&doc),
            doc: Arc::new(doc),
            children: Vec::new(),
        },
        images,
        size_in: [width / MM_PER_INCH, height / MM_PER_INCH],
        complete: complete && all_placed,
    })
}

fn load_page_bounds_only((file, page): &PageKey) -> Result<UnderlayPage, CadError> {
    let [width, height] = read_page_size_mm(file, *page)?;
    let doc = CadDocument::new();
    Ok(UnderlayPage {
        content: ResolvedXref {
            block_name: String::new(),
            raw_xref_path: String::new(),
            resolved_path: file.clone(),
            is_overlay: false,
            decode_ctx: crate::decode_ctx::DocDecodeCtx::from_doc(&doc, Some(file)),
            layer_states: HashMap::new(),
            text_styles: HashMap::new(),
            doc: Arc::new(doc),
            children: Vec::new(),
        },
        images: PageImages::new(),
        size_in: [width / MM_PER_INCH, height / MM_PER_INCH],
        complete: true,
    })
}

struct Loader {
    pages: UnderlayPages,
    room: usize,
    seen_images: HashSet<PathBuf>,
    bounds_only: bool,
}

impl Loader {
    /// Underlays on hidden layers are left out if `layers` is given.
    fn read(
        &mut self,
        doc: &CadDocument,
        path: &Path,
        layers: Option<&HashMap<String, LayerState>>,
    ) {
        for entity in doc.entities() {
            let EntityType::Underlay(underlay) = entity else {
                continue;
            };
            if underlay.underlay_type != UnderlayType::Pdf || !is_on(underlay) {
                continue;
            }
            if layers.is_some_and(|states| !crate::entity_is_visible(entity, states)) {
                continue;
            }
            if self.pages.len() >= MAX_PAGES || cad_kernel::request_ctx::request_cancelled() {
                return;
            }
            let Some(key) = page_key(doc, underlay, path) else {
                self.pages.entry(PageKey::default()).or_insert(None);
                continue;
            };
            if self.pages.contains_key(&key) {
                continue;
            }
            let page = if self.bounds_only {
                load_page_bounds_only(&key)
            } else {
                load_page(&key, &mut self.room, &mut self.seen_images)
            };
            if let Err(error) = &page {
                crate::cad_trace!("underlay.load_failed", "page" => key.1, "error" => error.to_string());
            }
            self.pages.insert(key, page.ok());
        }
    }

    fn read_xrefs(&mut self, xrefs: &[ResolvedXref]) {
        for xref in xrefs {
            self.read(&xref.doc, &xref.resolved_path, Some(&xref.layer_states));
            self.read_xrefs(&xref.children);
        }
    }
}

/// Read every page that a drawing and its external references show.
pub(super) fn load_pages(
    doc: &CadDocument,
    path: &Path,
    layers: &HashMap<String, LayerState>,
    xrefs: &[ResolvedXref],
) -> UnderlayPages {
    let mut loader = Loader {
        pages: UnderlayPages::new(),
        room: MAX_TOTAL_RASTER_DECODED_BYTES,
        seen_images: HashSet::new(),
        bounds_only: false,
    };
    loader.read(doc, path, Some(layers));
    loader.read_xrefs(xrefs);
    loader.pages
}

/// Read only PDF page dimensions for `inspect.bbox`, avoiding vector/raster decoding.
pub(super) fn load_bounds(
    doc: &CadDocument,
    path: &Path,
    layers: &HashMap<String, LayerState>,
    xrefs: &[ResolvedXref],
) -> UnderlayPages {
    let mut loader = Loader {
        pages: UnderlayPages::new(),
        room: 0,
        seen_images: HashSet::new(),
        bounds_only: true,
    };
    loader.read(doc, path, Some(layers));
    loader.read_xrefs(xrefs);
    loader.pages
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rich_ir::{
        build_rich_scene_ir_prepared, PreparedLayout, RichBuildOptions, RichPrimitive, RichSceneIR,
    };
    use acadrust::entities::Insert;
    use acadrust::tables::BlockRecord;
    use acadrust::types::Vector2;
    use acadrust::Handle;

    /// A page of 2 by 1 inches with a line at x = 1 inch, from y = 0.25 to y = 0.75.
    const PAGE: &str = "/MediaBox [0 0 144 72]";
    const LINE: &str = "1 w 72 18 m 72 54 l S";

    /// `Im0` has a red pixel on the left and a blue one on the right.
    fn write_pdf(path: &Path, pages: &[(&str, &str)]) {
        let kids: String = (0..pages.len()).map(|i| format!("{} 0 R ", 4 + 2 * i)).collect();
        let mut objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()).into_bytes(),
            b"<< /Type /XObject /Subtype /Image /Width 2 /Height 1 /ColorSpace /DeviceRGB \
              /BitsPerComponent 8 /Length 6 >>\nstream\n\xff\x00\x00\x00\x00\xff\nendstream".to_vec(),
        ];
        for (page, content) in pages {
            let stream = objects.len() + 2;
            objects.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R {page} /Contents {stream} 0 R \
                     /Resources << /XObject << /Im0 3 0 R >> >> >>"
                )
                .into_bytes(),
            );
            objects.push(
                format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
            );
        }
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for (i, object) in objects.iter().enumerate() {
            table += &format!("{:010} 00000 n \n", pdf.len());
            pdf.extend(format!("{} 0 obj\n", i + 1).bytes());
            pdf.extend(object);
            pdf.extend(b"\nendobj\n");
        }
        let start = pdf.len();
        pdf.extend(table.bytes());
        pdf.extend(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n", objects.len() + 1)
                .bytes(),
        );
        std::fs::write(path, pdf).unwrap();
    }

    fn attach(doc: &mut CadDocument, file: &str, page: &str, edit: impl FnOnce(&mut Underlay)) -> Handle {
        let handle = doc.allocate_handle();
        let mut definition = UnderlayDefinition::pdf(file, page);
        definition.handle = handle;
        doc.objects.insert(handle, ObjectType::UnderlayDefinition(definition));
        let mut underlay = Underlay::pdf();
        underlay.definition_handle = handle;
        underlay.common.layer = "SITE".to_owned();
        edit(&mut underlay);
        doc.add_entity(EntityType::Underlay(Box::new(underlay))).unwrap()
    }

    type Bounds = (f64, f64, f64, f64);

    fn draw(doc: &CadDocument, dir: &Path) -> (RichSceneIR, Option<Bounds>) {
        let path = dir.join("host.dxf");
        let prepared = PreparedLayout::prepare(doc, &path, "Model", false, true).unwrap();
        let options = RichBuildOptions::default();
        (build_rich_scene_ir_prepared(doc, &path, &prepared, &options), prepared.smart_bbox)
    }

    fn strokes(ir: &RichSceneIR) -> Vec<(Vec<[f64; 2]>, Option<u32>)> {
        ir.primitives
            .iter()
            .filter_map(|p| match p {
                RichPrimitive::StrokePolyline { pts, clip_id, .. } => Some((pts.clone(), *clip_id)),
                _ => None,
            })
            .collect()
    }

    #[track_caller]
    fn assert_points(got: &[[f64; 2]], want: &[[f64; 2]]) {
        let near = got.len() == want.len()
            && got.iter().zip(want).all(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-4);
        assert!(near, "{got:?} != {want:?}");
    }

    #[test]
    fn a_page_is_drawn_at_its_printed_size() {
        let dir = tempfile::tempdir().unwrap();
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, LINE)]);
        let mut doc = CadDocument::new();
        let handle = attach(&mut doc, "C:\\jobs\\site.pdf", "1", |u| {
            u.insertion_point = Vector3::new(10.0, 20.0, 0.0);
            u.set_scale(2.0);
        });
        let (ir, bounds) = draw(&doc, dir.path());
        let strokes = strokes(&ir);
        let [(line, None), (edge, None)] = &strokes[..] else {
            panic!("the line and the edge of the page: {:?}", ir.primitives);
        };
        assert_points(line, &[[12.0, 20.5], [12.0, 21.5]]);
        assert_points(edge, &[[10.0, 20.0], [14.0, 20.0], [14.0, 22.0], [10.0, 22.0]]);
        let (x0, y0, x1, y1) = bounds.unwrap();
        assert_points(&[[x0, y0], [x1, y1]], &[[10.0, 20.0], [14.0, 22.0]]);
        assert_eq!(ir.unsupported_count, 0, "{:?}", ir.unsupported_kinds);
        // Everything belongs to the underlay: its layer and its handle.
        for primitive in &ir.primitives {
            assert_eq!(ir.styles.get(primitive.style_id()).unwrap().layer_name, "SITE");
        }
        let runs: Vec<_> = ir.origins.runs.0.iter().map(|(span, (h, _, _))| (span.clone(), *h)).collect();
        assert_eq!(runs, [(0..2, handle.value())]);
    }

    #[test]
    fn dashes_grow_with_the_page() {
        let dir = tempfile::tempdir().unwrap();
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, "[9 9] 0 d 0 36 m 144 36 l S")]);
        for scale in [1.0, 25.4] {
            let mut doc = CadDocument::new();
            attach(&mut doc, "site.pdf", "1", |u| u.set_scale(scale));
            let (ir, _) = draw(&doc, dir.path());
            let style = ir.styles.get(ir.primitives[0].style_id()).unwrap();
            assert_eq!(style.linetype_name, "dashed");
            assert!((style.world_lt_scale() - scale / MM_PER_INCH).abs() < 1e-9, "{style:?}");
        }
    }

    #[test]
    fn the_named_page_keeps_its_own_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let turned = "/MediaBox [0 0 144 72] /Rotate 90";
        write_pdf(&dir.path().join("set.pdf"), &[(PAGE, "72 0 m 72 72 l S"), (turned, LINE)]);
        let mut doc = CadDocument::new();
        attach(&mut doc, "set.pdf", "2", |u| u.rotation = std::f64::consts::FRAC_PI_2);
        let strokes = strokes(&draw(&doc, dir.path()).0);
        // The page is shown 1 wide and 2 high. The underlay turns it to the left again.
        assert_points(&strokes[1].0, &[[0.0, 0.0], [0.0, 1.0], [-2.0, 1.0], [-2.0, 0.0]]);
        let mut line = strokes[0].0.clone();
        line.sort_by(|a, b| a[1].total_cmp(&b[1]));
        assert_points(&line, &[[-1.0, 0.25], [-1.0, 0.75]]);
    }

    #[test]
    fn a_clip_boundary_cuts_the_page_while_it_is_active() {
        let dir = tempfile::tempdir().unwrap();
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, LINE)]);
        let part = [[0.5, 0.0], [1.5, 0.0], [1.5, 0.5], [0.5, 0.5]];
        let whole = [[0.0, 0.0], [2.0, 0.0], [2.0, 1.0], [0.0, 1.0]];
        for (active, inverted, edge) in [(true, false, part), (true, true, whole), (false, false, whole)] {
            let mut doc = CadDocument::new();
            attach(&mut doc, "site.pdf", "1", |u| {
                u.clip_boundary_vertices = vec![Vector2::new(0.5, 0.0), Vector2::new(1.5, 0.5)];
                u.flags.set(UnderlayDisplayFlags::CLIPPING, active);
                u.clip_inverted = inverted;
            });
            let (ir, bounds) = draw(&doc, dir.path());
            let strokes = strokes(&ir);
            assert_eq!((strokes[0].1, strokes[1].1), (active.then_some(0), None));
            assert_points(&strokes[1].0, &edge);
            let (x0, y0, x1, y1) = bounds.unwrap();
            assert_points(&[[x0, y0], [x1, y1]], &[edge[0], edge[2]]);
            assert_eq!(ir.clips.len(), usize::from(active));
            if let Some(clip) = ir.clips.first() {
                assert_points(&clip.polygon_world, &part);
                assert_eq!(clip.inverted, inverted);
            }
        }
    }

    #[test]
    fn an_underlay_that_is_off_shows_only_its_boundary() {
        let dir = tempfile::tempdir().unwrap();
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, LINE)]);
        let mut doc = CadDocument::new();
        attach(&mut doc, "site.pdf", "1", |u| {
            u.set_rectangular_clip(Vector2::new(0.0, 0.0), Vector2::new(1.0, 1.0));
            u.set_on(false);
        });
        let (ir, _) = draw(&doc, dir.path());
        assert_eq!((strokes(&ir).len(), ir.unsupported_count), (1, 0));
    }

    #[test]
    fn a_page_that_cannot_be_read_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let inside = dir.path().join("project");
        std::fs::create_dir(&inside).unwrap();
        write_pdf(&dir.path().join("outside.pdf"), &[(PAGE, LINE)]);
        write_pdf(&inside.join("site.pdf"), &[(PAGE, LINE)]);
        std::fs::write(inside.join("broken.pdf"), b"%PDF-1.4\n").unwrap();
        for (file, page) in [("gone.pdf", "1"), ("../outside.pdf", "1"), ("broken.pdf", "1"), ("site.pdf", "3")] {
            for clipped in [false, true] {
                let mut doc = CadDocument::new();
                attach(&mut doc, file, page, |u| {
                    if clipped {
                        u.set_rectangular_clip(Vector2::new(0.0, 0.0), Vector2::new(1.0, 1.0));
                    }
                });
                let (ir, _) = draw(&doc, &inside);
                assert_eq!(ir.unsupported_kinds, ["UNDERLAY"], "{file} {page}");
                assert_eq!(strokes(&ir).len(), usize::from(clipped), "{file} {page}");
            }
        }
    }

    #[test]
    fn a_file_that_turns_up_later_is_drawn() {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = CadDocument::new();
        attach(&mut doc, "site.pdf", "1", |_| {});
        let doc = Arc::new(doc);
        let host = dir.path().join("host.dxf");
        let drawn = |content: &str| {
            if !content.is_empty() {
                write_pdf(&dir.path().join("site.pdf"), &[(PAGE, content)]);
            }
            let prepared = PreparedLayout::prepare_cached(&doc, &host, "Model", false, true).unwrap();
            strokes(&build_rich_scene_ir_prepared(&doc, &host, &prepared, &RichBuildOptions::default())).len()
        };
        assert_eq!([drawn(""), drawn(LINE), drawn("")], [0, 2, 2]);
        assert_eq!(drawn("0 0 m 9 9 l S 1 0 0 RG 0 9 m 9 0 l S"), 3);
    }

    #[test]
    fn images_of_a_page_keep_their_place_and_order() {
        let dir = tempfile::tempdir().unwrap();
        let scan = "72 0 m 72 72 l S q 72 0 0 36 72 0 cm /Im0 Do Q 1 0 0 RG 0 36 m 144 36 l S";
        write_pdf(&dir.path().join("scan.pdf"), &[(PAGE, scan)]);
        let mut doc = CadDocument::new();
        attach(&mut doc, "scan.pdf", "1", |u| u.set_scale(10.0));
        let (ir, _) = draw(&doc, dir.path());
        let [_, RichPrimitive::RasterQuad(image), RichPrimitive::StrokePolyline { pts, .. }, _] =
            &ir.primitives[..]
        else {
            panic!("line, image, line, edge: {:?}", ir.primitives);
        };
        assert_points(pts, &[[0.0, 5.0], [20.0, 5.0]]);
        assert_points(&[image.spec.origin, image.spec.u_vec, image.spec.v_vec], &[[10.0, 0.0], [5.0, 0.0], [0.0, 5.0]]);
        assert_eq!(image.decoded.rgba_premul, [255, 0, 0, 255, 0, 0, 255, 255]);
        assert_eq!(ir.unsupported_count, 0, "{:?}", ir.unsupported_kinds);
    }

    /// A block `SHEET` and an external reference `CHILD` that each hold page 1 of `site.pdf`,
    /// inserted at uniform scale 3 at the given x.
    fn sheet_and_child(dir: &Path, inserts: &[(&str, f64)]) -> CadDocument {
        let sub = dir.join("xref");
        std::fs::create_dir_all(&sub).unwrap();
        write_pdf(&sub.join("site.pdf"), &[(PAGE, LINE)]);
        let mut child = CadDocument::new();
        attach(&mut child, "site.pdf", "1", |_| {});
        acadrust::DxfWriter::new(&child).write_to_file(sub.join("child.dxf")).unwrap();

        let mut doc = CadDocument::new();
        let owner = add_block(&mut doc, "SHEET");
        attach(&mut doc, "xref/site.pdf", "1", |u| u.common.owner_handle = owner);
        let mut reference = BlockRecord::new("CHILD");
        reference.flags.is_xref = true;
        reference.xref_path = "xref/child.dxf".to_owned();
        doc.block_records.add(reference).unwrap();
        for &(name, x) in inserts {
            insert_at(&mut doc, name, [x, 0.0], 3.0, None);
        }
        doc
    }

    #[test]
    fn each_holder_alone_frames_its_whole_page() {
        // Alone, each holder must reach the far corner of its page, not stop at the point where
        // the page is attached: the block page (100,0)-(106,3), the reference page (200,0)-(206,3).
        for (name, x, want) in [
            ("SHEET", 100.0, [[100.0, 0.0], [106.0, 3.0]]),
            ("CHILD", 200.0, [[200.0, 0.0], [206.0, 3.0]]),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let doc = sheet_and_child(dir.path(), &[(name, x)]);
            let (ir, bounds) = draw(&doc, dir.path());
            assert_eq!(ir.unsupported_count, 0, "{name}: {:?}", ir.unsupported_kinds);
            assert_bounds(bounds, want);
        }
    }

    #[test]
    fn a_page_follows_the_block_or_external_reference_that_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let doc = sheet_and_child(dir.path(), &[("SHEET", 100.0), ("CHILD", 200.0)]);
        let (ir, bounds) = draw(&doc, dir.path());
        assert_eq!(ir.unsupported_count, 0, "{:?}", ir.unsupported_kinds);
        let strokes = strokes(&ir);
        assert_eq!(strokes.len(), 4);
        assert_points(&strokes[0].0, &[[103.0, 0.75], [103.0, 2.25]]);
        assert_points(&strokes[1].0, &[[100.0, 0.0], [106.0, 0.0], [106.0, 3.0], [100.0, 3.0]]);
        assert_points(&strokes[2].0, &[[203.0, 0.75], [203.0, 2.25]]);
        assert_points(&strokes[3].0, &[[200.0, 0.0], [206.0, 0.0], [206.0, 3.0], [200.0, 3.0]]);
        // The view takes in both whole pages, not only the points where they are attached.
        assert_bounds(bounds, [[100.0, 0.0], [206.0, 3.0]]);
    }

    #[test]
    fn each_page_run_names_its_holder_ancestry_and_source_document() {
        // A run is (handle, ancestry path, source document). A page attached at the top of the
        // host drawing has no ancestry and belongs to the host document (0).
        let dir = tempfile::tempdir().unwrap();
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, LINE)]);
        let mut doc = CadDocument::new();
        let handle = attach(&mut doc, "site.pdf", "1", |_| {});
        let (ir, _) = draw(&doc, dir.path());
        assert_eq!(ir.origins.runs.0, [(0..2, (handle.value(), 0, 0))]);

        // In a block the run keeps the block ancestry but stays in the host document; in an
        // external reference it moves to that reference's own document, never the host's.
        let dir = tempfile::tempdir().unwrap();
        let doc = sheet_and_child(dir.path(), &[("SHEET", 100.0), ("CHILD", 200.0)]);
        let (ir, _) = draw(&doc, dir.path());
        let runs = &ir.origins.runs.0;
        let [(sheet, (_, sheet_path, sheet_doc)), (child, (_, _, child_doc))] = &runs[..] else {
            panic!("one run per page: {runs:?}");
        };
        assert_eq!((sheet.clone(), child.clone()), (0..2, 2..4), "{runs:?}");
        assert_eq!(*sheet_doc, 0, "{runs:?}");
        assert_ne!(*sheet_path, 0, "{runs:?}");
        assert_eq!(ir.origins.path(*sheet_path).0.to_vec(), ["SHEET"]);
        assert_ne!(*child_doc, 0, "{runs:?}");
    }

    #[test]
    fn a_mirrored_or_turned_holder_frames_its_page_where_it_lands() {
        // At uniform size 3 the page is 6 by 3. Mirrored in x it lies left of the insertion
        // point; turned a quarter to the left it stands 3 wide and 6 high, also to the left.
        let mirrored = ([-3.0, 3.0], 0.0, [[94.0, 0.0], [100.0, 3.0]]);
        let turned = ([3.0, 3.0], std::f64::consts::FRAC_PI_2, [[97.0, 0.0], [100.0, 6.0]]);
        for name in ["SHEET", "CHILD"] {
            for ([sx, sy], rotation, want) in [mirrored, turned] {
                let dir = tempfile::tempdir().unwrap();
                let mut doc = sheet_and_child(dir.path(), &[]);
                let mut insert = Insert::new(name, Vector3::new(100.0, 0.0, 0.0));
                insert.set_x_scale(sx);
                insert.set_y_scale(sy);
                insert.rotation = rotation;
                doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
                let (_, bounds) = draw(&doc, dir.path());
                // Not the attachment point alone, and not the page on the wrong side of it.
                assert_bounds(bounds, want);
            }
        }
    }

    fn add_block(doc: &mut CadDocument, name: &str) -> Handle {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        let handle = block.handle;
        doc.block_records.add(block).unwrap();
        handle
    }

    fn insert_at(doc: &mut CadDocument, name: &str, [x, y]: [f64; 2], scale: f64, owner: Option<Handle>) {
        let mut insert = Insert::new(name, Vector3::new(x, y, 0.0));
        insert.set_x_scale(scale);
        insert.set_y_scale(scale);
        if let Some(owner) = owner {
            insert.common.owner_handle = owner;
        }
        doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    }

    #[track_caller]
    fn assert_bounds(bounds: Option<Bounds>, want: [[f64; 2]; 2]) {
        let (x0, y0, x1, y1) = bounds.expect("the layout has bounds");
        assert_points(&[[x0, y0], [x1, y1]], &want);
    }

    #[test]
    fn a_clipped_page_two_blocks_down_still_sets_the_view() {
        let dir = tempfile::tempdir().unwrap();
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, LINE)]);
        let mut doc = CadDocument::new();
        let inner = add_block(&mut doc, "INNER");
        attach(&mut doc, "site.pdf", "1", |u| {
            u.common.owner_handle = inner;
            u.set_rectangular_clip(Vector2::new(0.5, 0.0), Vector2::new(1.5, 0.5));
        });
        let outer = add_block(&mut doc, "OUTER");
        insert_at(&mut doc, "INNER", [10.0, 0.0], 2.0, Some(outer));
        insert_at(&mut doc, "OUTER", [100.0, 0.0], 1.0, None);
        let (ir, bounds) = draw(&doc, dir.path());
        assert_eq!(ir.unsupported_count, 0, "{:?}", ir.unsupported_kinds);
        // Only the part inside the clip boundary is shown: 100 + 10 + 2 * (0.5 to 1.5).
        assert_bounds(bounds, [[111.0, 0.0], [113.0, 1.0]]);
    }

    #[test]
    fn a_page_counts_when_a_sparse_block_is_measured_leaf_by_leaf() {
        let dir = tempfile::tempdir().unwrap();
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, LINE)]);
        let mut doc = CadDocument::new();
        let sheet = add_block(&mut doc, "SHEET");
        attach(&mut doc, "site.pdf", "1", |u| u.common.owner_handle = sheet);
        // Enough small leaves that the lone insert is replaced by the bounds of each leaf.
        for i in 0..12 {
            let y = 0.1 + 0.05 * f64::from(i);
            let mut line = acadrust::entities::Line::from_coords(0.5, y, 0.0, 1.5, y, 0.0);
            line.common.owner_handle = sheet;
            doc.add_entity(EntityType::Line(line)).unwrap();
        }
        insert_at(&mut doc, "SHEET", [50.0, 0.0], 1.0, None);
        let (_, bounds) = draw(&doc, dir.path());
        assert_bounds(bounds, [[50.0, 0.0], [52.0, 1.0]]);
    }

    #[test]
    fn a_page_that_is_not_shown_does_not_widen_its_block() {
        let dir = tempfile::tempdir().unwrap();
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, LINE)]);
        for (file, on) in [("gone.pdf", true), ("broken.pdf", true), ("site.pdf", false)] {
            std::fs::write(dir.path().join("broken.pdf"), b"%PDF-1.4\n").unwrap();
            let mut doc = CadDocument::new();
            let sheet = add_block(&mut doc, "SHEET");
            attach(&mut doc, file, "1", |u| {
                u.common.owner_handle = sheet;
                u.set_on(on);
            });
            let mut line = acadrust::entities::Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0);
            line.common.owner_handle = sheet;
            doc.add_entity(EntityType::Line(line)).unwrap();
            insert_at(&mut doc, "SHEET", [100.0, 0.0], 3.0, None);
            let (_, bounds) = draw(&doc, dir.path());
            // Only the line: a page that is off or cannot be read has no outline to reach.
            assert_bounds(bounds, [[100.0, 0.0], [103.0, 3.0]]);
        }
    }

    #[test]
    fn a_page_in_a_block_of_an_external_reference_sets_the_view() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("xref");
        std::fs::create_dir(&sub).unwrap();
        write_pdf(&sub.join("site.pdf"), &[(PAGE, LINE)]);
        let mut child = CadDocument::new();
        let inner = add_block(&mut child, "INNER");
        attach(&mut child, "site.pdf", "1", |u| u.common.owner_handle = inner);
        insert_at(&mut child, "INNER", [10.0, 0.0], 1.0, None);
        acadrust::DxfWriter::new(&child).write_to_file(sub.join("child.dxf")).unwrap();

        let mut doc = CadDocument::new();
        let mut reference = BlockRecord::new("CHILD");
        reference.flags.is_xref = true;
        reference.xref_path = "xref/child.dxf".to_owned();
        doc.block_records.add(reference).unwrap();
        insert_at(&mut doc, "CHILD", [200.0, 0.0], 3.0, None);
        let (ir, bounds) = draw(&doc, dir.path());
        assert_eq!(ir.unsupported_count, 0, "{:?}", ir.unsupported_kinds);
        // The page lies from 10 to 12 in the reference, 230 to 236 once placed.
        assert_bounds(bounds, [[230.0, 0.0], [236.0, 3.0]]);
    }

    #[test]
    fn invalid_page_name_fails_closed_instead_of_drawing_page_one() {
        let dir = tempfile::tempdir().unwrap();
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, LINE)]);
        for bad in ["0", "Page 1", "Sheet 2", "", "abc"] {
            let mut doc = CadDocument::new();
            attach(&mut doc, "site.pdf", bad, |_| {});
            let (ir, bounds) = draw(&doc, dir.path());
            assert!(ir.unsupported_count > 0, "bad page {bad:?} must report unsupported");
            assert!(bounds.is_none(), "bad page {bad:?} must not emit page 1 bounds");
        }
    }

    #[test]
    fn shared_image_across_pages_is_charged_once() {
        let dir = tempfile::tempdir().unwrap();
        let draw_img = "144 0 0 72 0 0 cm /Im0 Do";
        write_pdf(&dir.path().join("book.pdf"), &[(PAGE, draw_img), (PAGE, draw_img)]);
        let mut seen = HashSet::new();
        let mut room = 8; // 2x1 RGBA = exactly 8 bytes
        let p1 = load_page(&(dir.path().join("book.pdf"), 1), &mut room, &mut seen).unwrap();
        let p2 = load_page(&(dir.path().join("book.pdf"), 2), &mut room, &mut seen).unwrap();
        assert!(p1.complete && p2.complete);
        assert_eq!(room, 0);
        assert_eq!(seen.len(), 1);
    }

    #[test]
    fn inspect_bbox_matches_render_bbox_for_pdf_underlay() {
        let dir = tempfile::tempdir().unwrap();
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, LINE)]);
        let mut doc = CadDocument::new();
        attach(&mut doc, "site.pdf", "1", |_| {});
        let (_, render_bounds) = draw(&doc, dir.path());
        let path = dir.path().join("host.dxf");
        let layer_states = crate::build_layer_states(&doc);
        let ents: Vec<&EntityType> = doc.entities().collect();
        let mut boxes = Vec::new();
        let mut is_text = Vec::new();
        let inspect = crate::rich_ir::normalize::compute_smart_bbox_details_for_inspect(
            &doc,
            &path,
            &crate::decode_ctx::DocDecodeCtx::from_doc(&doc, Some(path.as_path())),
            "Model",
            &ents,
            &layer_states,
            &HashMap::new(),
            &crate::scene_ir::XClipIndex::default(),
            1.0,
            0.0,
            false,
            1,
            &mut boxes,
            &mut is_text,
        );
        assert_eq!(inspect.map(|r| r.sheet), render_bounds);
    }

    #[test]
    fn a_reference_or_underlay_on_a_constraint_layer_frames_neither_render_nor_inspect_1329() {
        // Each holder of page 1 of `site.pdf` sits on a dimensional-constraint layer, so it never
        // plots: a top-level underlay, the block `SHEET` and the external reference `CHILD`.
        // Only the plotted line (0,0)-(1,1) may frame the sheet, in render and inspect alike.
        for (holder, layer) in [
            (None, "*ADSK_CONSTRAINTS"),
            (Some("SHEET"), "*ADSK_CONSTRAINTS_2"),
            (Some("CHILD"), "*LayerNameForDynamicConstraint"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut doc = sheet_and_child(dir.path(), &[]);
            doc.add_entity(EntityType::Line(acadrust::entities::Line::from_coords(
                0.0, 0.0, 0.0, 1.0, 1.0, 0.0,
            )))
            .unwrap();
            match holder {
                None => {
                    attach(&mut doc, "xref/site.pdf", "1", |u| {
                        u.common.layer = layer.to_owned();
                        u.insertion_point = Vector3::new(100.0, 0.0, 0.0);
                    });
                }
                Some(name) => {
                    let mut insert = Insert::new(name, Vector3::new(200.0, 0.0, 0.0));
                    insert.set_x_scale(3.0);
                    insert.set_y_scale(3.0);
                    insert.common.layer = layer.to_owned();
                    doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
                }
            }
            let (_, render_bounds) = draw(&doc, dir.path());
            assert_bounds(render_bounds, [[0.0, 0.0], [1.0, 1.0]]);

            let path = dir.path().join("host.dxf");
            let layer_states = crate::build_layer_states(&doc);
            let model = doc.block_records.get("*Model_Space").expect("model space");
            let ents: Vec<&EntityType> =
                model.entity_handles.iter().filter_map(|h| doc.get_entity(*h)).collect();
            // As the inspect walk leaves them: only the line frames, the constraint holder does not.
            let mut boxes = vec![(0.0, 0.0, 1.0, 1.0)];
            let mut is_text = vec![false];
            let inspect = crate::rich_ir::normalize::compute_smart_bbox_details_for_inspect(
                &doc,
                &path,
                &crate::decode_ctx::DocDecodeCtx::from_doc(&doc, Some(path.as_path())),
                "Model",
                &ents,
                &layer_states,
                &HashMap::new(),
                &crate::scene_ir::XClipIndex::default(),
                1.0,
                0.0,
                false,
                1,
                &mut boxes,
                &mut is_text,
            );
            assert_eq!(inspect.map(|r| r.sheet), render_bounds, "{holder:?} on {layer}");
        }
    }

    #[test]
    fn host_image_cannot_hijack_page_image_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let draw_img = "144 0 0 72 0 0 cm /Im0 Do";
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, draw_img)]);
        let mut seen = HashSet::new();
        let mut room = MAX_TOTAL_RASTER_DECODED_BYTES;
        let page = load_page(&(dir.path().join("site.pdf"), 1), &mut room, &mut seen).unwrap();
        let key = page.images.keys().next().expect("pdf image key").to_string_lossy().into_owned();

        let mut doc = CadDocument::new();
        attach(&mut doc, "site.pdf", "1", |_| {});
        let mut spoof =
            acadrust::entities::RasterImage::new(&key, Vector3::new(10.0, 0.0, 0.0), 2.0, 1.0);
        spoof.flags = acadrust::entities::raster_image::ImageDisplayFlags::SHOW_IMAGE;
        doc.add_entity(EntityType::RasterImage(Box::new(spoof))).unwrap();

        let (ir, _) = draw(&doc, dir.path());
        let quads = ir.primitives.iter().filter(|p| matches!(p, RichPrimitive::RasterQuad(_))).count();
        assert_eq!(quads, 1, "only the PDF underlay image may render in-memory pixels");
    }

    #[test]
    fn page_image_budget_blocks_decode_before_allocation() {
        let dir = tempfile::tempdir().unwrap();
        let draw_img = "144 0 0 72 0 0 cm /Im0 Do";
        write_pdf(&dir.path().join("site.pdf"), &[(PAGE, draw_img)]);
        let mut seen = HashSet::new();
        let mut room = 4; // smaller than 2x1 RGBA (8 bytes)
        let page = load_page(&(dir.path().join("site.pdf"), 1), &mut room, &mut seen).unwrap();
        assert!(!page.complete, "image exceeding room must mark page incomplete");
        assert!(page.images.is_empty(), "oversized image must not be decoded");
        assert_eq!(room, 4);
    }
}
