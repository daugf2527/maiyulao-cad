//! Default styles that an older DWG cannot hold.
//!
//! A DXF without an OBJECTS section gets the default objects of the library, among them a table
//! style and a multileader style `Standard`. A DWG before R2004 has neither, and one before R2007
//! can lack the second, so the writer leaves them out. Nothing of the drawing is lost with them.

use super::references::same_object;
use acadrust::{
    objects::{MultiLeaderStyle, ObjectType, TableStyle},
    CadDocument, DxfVersion, EntityType, Handle,
};
use std::collections::HashSet;

/// Default styles, and the dictionaries that list them, which are not in the saved drawing.
pub(super) struct LeftOut {
    root: Handle,
    handles: HashSet<Handle>,
}

impl LeftOut {
    pub(super) fn find(expected: &CadDocument, actual: &CadDocument) -> Self {
        let root = expected.header.named_objects_dict_handle;
        let mut handles = HashSet::new();
        if let (true, Some(ObjectType::Dictionary(names))) =
            (expected.version < DxfVersion::AC1021, expected.objects.get(&root))
        {
            for name in ["ACAD_TABLESTYLE", "ACAD_MLEADERSTYLE"] {
                let Some(list) = names.get(name) else { continue };
                let Some(styles) = default_styles(expected, list) else { continue };
                if std::iter::once(&list).chain(&styles).all(|h| !actual.objects.contains_key(h)) {
                    handles.extend(styles);
                    handles.insert(list);
                }
            }
        }
        Self { root, handles }
    }

    /// Whether `object` is one of them, or the root dictionary that only lost their names.
    pub(super) fn explains(&self, handle: Handle, object: &ObjectType, actual: &CadDocument) -> bool {
        if self.handles.contains(&handle) {
            return true;
        }
        let ObjectType::Dictionary(root) = object else { return false };
        if handle != self.root || self.handles.is_empty() {
            return false;
        }
        let mut kept = root.clone();
        kept.entries.retain(|(_, h)| !self.handles.contains(h));
        actual
            .objects
            .get(&handle)
            .is_some_and(|saved| same_object(&ObjectType::Dictionary(kept), saved))
    }
}

/// The styles of a dictionary, if all of them are unchanged defaults that nothing refers to.
fn default_styles(doc: &CadDocument, dictionary: Handle) -> Option<Vec<Handle>> {
    let Some(ObjectType::Dictionary(list)) = doc.objects.get(&dictionary) else {
        return None;
    };
    let styles: Vec<Handle> = list.entries.iter().map(|(_, h)| *h).collect();
    let unchanged = list.xdictionary_handle.is_none()
        && styles.iter().chain([&dictionary]).all(|h| !doc.object_xdata.contains_key(h))
        && styles.iter().all(|h| match doc.objects.get(h) {
            Some(ObjectType::TableStyle(style)) => is_default_table_style(doc, style),
            Some(ObjectType::MultiLeaderStyle(style)) => is_default_multileader_style(doc, style),
            _ => false,
        });
    let used = |e: &EntityType| match e {
        EntityType::Table(t) => t.table_style_handle.is_some_and(|h| styles.contains(&h)),
        EntityType::MultiLeader(m) => m.style_handle.is_some_and(|h| styles.contains(&h)),
        _ => false,
    };
    (unchanged && !doc.entities().any(used)).then_some(styles)
}

fn is_default_table_style(doc: &CadDocument, style: &TableStyle) -> bool {
    let mut default = TableStyle::standard();
    default.handle = style.handle;
    default.owner_handle = style.owner_handle;
    // The text style of the source keeps its own handle, the same one in all rows.
    let text_style = style.data_row_style.text_style_handle;
    default.set_all_text_styles("Standard", text_style);
    *style == default && is_standard_text_style(doc, text_style)
}

fn is_default_multileader_style(doc: &CadDocument, style: &MultiLeaderStyle) -> bool {
    let mut default = MultiLeaderStyle::standard();
    default.handle = style.handle;
    default.owner_handle = style.owner_handle;
    default.text_style_handle = style.text_style_handle;
    *style == default && is_standard_text_style(doc, style.text_style_handle)
}

/// Whether the text style with this handle, if there is one, is `Standard`.
fn is_standard_text_style(doc: &CadDocument, handle: Option<Handle>) -> bool {
    doc.text_styles
        .iter()
        .filter(|s| Some(s.handle) == handle)
        .all(|s| s.name.eq_ignore_ascii_case("Standard"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health_annotate::{annotate_review_dxf_with_strict_opts, ReviewAnnotation};
    use crate::writeback::writeback_differences;
    use acadrust::{entities::MultiLeader, DwgWriter, Line};
    use std::path::Path;

    fn drawing() -> CadDocument {
        let mut doc = CadDocument::with_version(DxfVersion::AC1015);
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 10., 0., 0.)))
            .expect("line");
        doc
    }

    /// The dictionary of the root with this name, and the first style in it.
    fn listed(doc: &CadDocument, name: &str) -> (Handle, Handle) {
        let dictionary = |h: Handle| match doc.objects.get(&h) {
            Some(ObjectType::Dictionary(d)) => d,
            other => panic!("not a dictionary: {other:?}"),
        };
        let list = dictionary(doc.header.named_objects_dict_handle).get(name).expect(name);
        (list, dictionary(list).entries[0].1)
    }

    /// What is reported after the drawing is saved as DWG and read again.
    fn differences(doc: &CadDocument) -> Vec<String> {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("out.dwg");
        DwgWriter::write_to_writer(std::fs::File::create(&path).expect("file"), doc).expect("DWG");
        let (saved, _) = crate::load_cad_doc(&path).expect("readback");
        writeback_differences(doc, &saved)
    }

    #[test]
    fn default_styles_of_an_r2000_drawing_are_no_loss() {
        assert_eq!(differences(&drawing()), Vec::<String>::new());
    }

    #[test]
    fn a_changed_or_added_style_is_still_reported() {
        let mut table = drawing();
        let (_, h) = listed(&table, "ACAD_TABLESTYLE");
        let Some(ObjectType::TableStyle(style)) = table.objects.get_mut(&h) else { panic!() };
        style.horizontal_margin += 1.;

        let mut leader = drawing();
        let (_, h) = listed(&leader, "ACAD_MLEADERSTYLE");
        let Some(ObjectType::MultiLeaderStyle(style)) = leader.objects.get_mut(&h) else { panic!() };
        style.text_height = 3.5;

        let mut added = drawing();
        let (list, _) = listed(&added, "ACAD_TABLESTYLE");
        let mut style = TableStyle::new("Doors");
        style.handle = added.allocate_handle();
        style.owner_handle = list;
        let Some(ObjectType::Dictionary(styles)) = added.objects.get_mut(&list) else { panic!() };
        styles.add_entry("Doors", style.handle);
        added.objects.insert(style.handle, ObjectType::TableStyle(Box::new(style)));

        for (doc, lost) in [(table, 2), (leader, 2), (added, 3)] {
            let found = differences(&doc);
            assert!(found.contains(&format!("objects({lost})")), "{found:?}");
            assert!(found.iter().any(|s| s.starts_with("object_content(1")), "{found:?}");
        }
    }

    #[test]
    fn a_style_in_use_or_with_data_is_not_left_out() {
        let doc = drawing();
        let (list, style) = listed(&doc, "ACAD_MLEADERSTYLE");
        assert_eq!(default_styles(&doc, list), Some(vec![style]));

        let mut used = doc.clone();
        let mut leader = MultiLeader::new();
        leader.style_handle = Some(style);
        used.add_entity(EntityType::MultiLeader(Box::new(leader))).expect("multileader");
        assert_eq!(default_styles(&used, list), None);

        let mut data = doc.clone();
        data.object_xdata.insert(style, acadrust::xdata::ExtendedData::default());
        assert_eq!(default_styles(&data, list), None);

        let mut font = doc.clone();
        let mut text = acadrust::TextStyle::new("Notes");
        text.handle = font.allocate_handle();
        let Some(ObjectType::MultiLeaderStyle(s)) = font.objects.get_mut(&style) else { panic!() };
        s.text_style_handle = Some(text.handle);
        font.text_styles.add(text).expect("text style");
        assert_eq!(default_styles(&font, list), None);
    }

    /// The rows of a table style store the name of the text style as well as its handle.
    #[test]
    fn a_table_style_with_another_text_style_is_not_left_out() {
        let mut doc = drawing();
        let (list, style) = listed(&doc, "ACAD_TABLESTYLE");
        assert_eq!(default_styles(&doc, list), Some(vec![style]));

        let mut text = acadrust::TextStyle::new("Notes");
        text.handle = doc.allocate_handle();
        let Some(ObjectType::TableStyle(s)) = doc.objects.get_mut(&style) else { panic!() };
        s.set_all_text_styles("Standard", Some(text.handle));
        doc.text_styles.add(text).expect("text style");
        assert_eq!(default_styles(&doc, list), None);
    }

    /// Drawings with only a header and entities, as many programs write them.
    #[test]
    fn dxf_without_objects_is_annotated_as_dwg() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/synthetic_refactor");
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["tiny", "two"] {
            let source = fixtures.join(format!("{name}.dxf"));
            let target = dir.path().join(format!("{name}.dwg"));
            let note = ReviewAnnotation {
                x: 0.,
                y: 0.,
                message: "CHECK".into(),
                radius: None,
                severity: None,
            };
            let done = annotate_review_dxf_with_strict_opts(
                source.to_str().expect("utf8"),
                target.to_str().expect("utf8"),
                &[note],
                false,
                None,
                "Model",
                false,
                false,
                true,
            )
            .expect(name);
            assert!(!done.degraded && done.write_warnings.is_empty(), "{:?}", done.write_warnings);
            assert!(target.is_file());
        }
    }
}
