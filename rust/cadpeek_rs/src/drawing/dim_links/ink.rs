//! Measured extents for one unwrapped decimal run. Only an explicit
//! family-to-file binding may affect a drawing. Never open paths from STYLE.
use crate::lazy_font::LazyFont;
use acadrust::{
    entities::{mtext::DrawingDirection, AttachmentPoint},
    tables::DimStyle,
    CadDocument, EntityType,
};
use skrifa::{
    instance::{LocationRef, Size},
    FontRef, MetadataProvider,
};
use std::{collections::BTreeMap, path::Path};

pub(super) type Fonts = BTreeMap<String, String>;

pub(super) struct Ink {
    pub width: f64,
    pub height: f64,
    pub clearance: f64,
}

fn measure(font: &LazyFont, text: &str, height: f64, width_factor: f64) -> Option<(f64, f64)> {
    let bytes = font.krilla_data();
    let face = FontRef::from_index(bytes.as_ref(), font.face_index()).ok()?;
    let cmap = face.charmap();
    if cmap.is_symbol() {
        return None;
    }
    let metrics = face.glyph_metrics(Size::unscaled(), LocationRef::new(&[]));
    let glyph = |c: char| cmap.map(c).filter(|g| g.to_u32() != 0);
    // CAD nominal height is the baseline-to-top of the uppercase A.
    let cap = metrics.bounds(glyph('A')?)?.y_max;
    if cap <= 0. {
        return None;
    }
    let scale = height / f64::from(cap);
    let mut pen = 0.;
    let (mut left, mut right) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut bottom, mut top) = (f32::INFINITY, f32::NEG_INFINITY);
    for ch in text.chars() {
        let g = glyph(ch)?;
        let b = metrics.bounds(g)?;
        left = left.min(pen + f64::from(b.x_min));
        right = right.max(pen + f64::from(b.x_max));
        bottom = bottom.min(b.y_min);
        top = top.max(b.y_max);
        pen += f64::from(metrics.advance_width(g)?);
    }
    let w = (right - left) * scale * width_factor;
    let h = f64::from(top - bottom) * scale;
    (w.is_finite() && h.is_finite() && w > 0. && h > 0.).then_some((w, h))
}

pub(super) fn layout(
    doc: &CadDocument,
    style: &DimStyle,
    parts: &[EntityType],
    label: &str,
    fonts: &Fonts,
) -> Option<Ink> {
    let t = parts.iter().find_map(|e| match e {
        EntityType::MText(t) => Some(t),
        _ => None,
    })?;
    if fonts.is_empty()
        || style.dimtad != 1
        || style.dimscale <= 0.
        || style.dimgap < 0.
        || style.annotative
        || style.dimtxtdirection
        || !style.dimpost.is_empty()
        || !t.style.eq_ignore_ascii_case(&style.dimtxsty)
        || t.attachment_point != AttachmentPoint::MiddleCenter
        || t.drawing_direction != DrawingDirection::LeftToRight
        || t.rectangle_width != 0.
        || t.is_annotative
        || !crate::writeback::close(t.height, style.dimtxt * style.dimscale)
        || !label.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let ts = doc.text_styles.get(&t.style)?;
    if ts.height != 0.
        || ts.oblique_angle != 0.
        || ts.is_vertical
        || ts.flags.backward
        || ts.flags.upside_down
        || ts.is_shape_file
        || !ts.big_font_file.is_empty()
        || ts.true_type_font.is_empty()
    {
        return None;
    }
    let path = fonts.get(&ts.true_type_font)?;
    let file = Path::new(path);
    if !file.is_absolute() || !file.is_file() {
        return None;
    }
    let (font, source) = crate::render::load_font_with_source(Some(path))?;
    if source != *path {
        return None;
    }
    let (width, height) = measure(&font, label, t.height, ts.width_factor)?;
    let clearance = style.dimgap * style.dimscale;
    clearance.is_finite().then_some(Ink {
        width,
        height,
        clearance,
    })
}
