//! Shared document defaults for one-shot drawings and incremental sessions.
use super::{
    entities::{point, positive, valid_name},
    schema::{LayerSpec, TextStyleSpec},
};
use crate::CadError;
use acadrust::{
    tables::{DimStyle, TextStyle},
    CadDocument, Layer, Vector2,
};
use serde_json::Value;

pub(super) fn new_document(
    version: Option<&str>,
    units: &str,
    point_display_mode: Option<i16>,
    point_display_size: Option<f64>,
) -> Result<CadDocument, CadError> {
    let mut doc = super::document::init_created_doc(version, units)?;
    if let Some(mode) = point_display_mode {
        if !matches!(mode, 0..=4 | 32..=36 | 64..=68 | 96..=100) {
            return Err(CadError::invalid_args(
                "invalid point_display_mode ($PDMODE)",
            ));
        }
        doc.header.point_display_mode = mode;
    }
    if let Some(size) = point_display_size {
        if !size.is_finite() {
            return Err(CadError::invalid_args(
                "point_display_size ($PDSIZE) must be finite",
            ));
        }
        doc.header.point_display_size = size;
    }
    Ok(doc)
}

/// Size the default label relative to the shortest dimension in drawing units.
///
/// Pass every object the drawing adds: its entities and its `add` operations
/// (`add_operations`). A dimension written after an edit is an `add` operation (#1349)
/// and sizes the label like one written before it. Aliases (`start`/`end`) must already
/// be renamed (`field_aliases::normalize`).
pub(super) fn infer_dimension_height<'a>(items: impl IntoIterator<Item = &'a Value>) -> f64 {
    items
        .into_iter()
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
            (span > 0.0).then_some(span / 24.0)
        })
        .reduce(f64::min)
        .unwrap_or(2.5)
}

/// The `add` operations among `operations`: the objects a script writes after an edit (#1349).
pub(super) fn add_operations(operations: &[Value]) -> impl Iterator<Item = &Value> {
    operations
        .iter()
        .filter(|op| op.get("op").and_then(Value::as_str) == Some("add"))
}

/// DIMCEN over DIMTXT, as in AutoCAD's imperial Standard style (0.09 to 0.18).
pub(super) const CENTER_MARK_PER_HEIGHT: f64 = 0.5;

pub(super) fn set_dimension_height(doc: &mut CadDocument, h: f64) -> Result<(), CadError> {
    let style = doc
        .dim_styles
        .get_mut("Standard")
        .ok_or_else(|| CadError::invalid_args("missing Standard dimension style"))?;
    style.dimtxt = positive(h, "dimension_height").map_err(CadError::invalid_args)?;
    style.dimzin = 10;
    style.dimdec = 3;
    style.dimadec = style.dimdec;
    style.dimasz = h * 0.7;
    style.dimexe = h * 0.5;
    style.dimexo = h * 0.25;
    style.dimcen = h * CENTER_MARK_PER_HEIGHT;
    style.dimgap = 0.0;
    Ok(())
}

/// The Standard dimension style of a drawing created with
/// `dimension_height: h`, which is all `cad.Drawing` lets a script set of it.
pub(crate) fn created_standard_dim_style(h: f64) -> Result<DimStyle, CadError> {
    let mut doc = super::document::init_created_doc(None, "mm")?;
    set_dimension_height(&mut doc, h)?;
    doc.dim_styles
        .get("Standard")
        .cloned()
        .ok_or_else(|| CadError::invalid_args("missing Standard dimension style"))
}

/// Whether dimensions drawn with `a` and with `b` get the same sizes and
/// number format: the DIMSCALE in effect and every variable
/// `set_dimension_height` writes, compared exactly. Keep it in step with
/// `set_dimension_height`.
pub(crate) fn same_dimension_sizes(a: &DimStyle, b: &DimStyle) -> bool {
    use super::dimensions::dimension_scale;
    dimension_scale(a) == dimension_scale(b)
        && (a.dimtxt, a.dimasz, a.dimexe, a.dimexo, a.dimcen, a.dimgap)
            == (b.dimtxt, b.dimasz, b.dimexe, b.dimexo, b.dimcen, b.dimgap)
        && (a.dimzin, a.dimdec, a.dimadec) == (b.dimzin, b.dimdec, b.dimadec)
}

pub(super) fn add_layer(doc: &mut CadDocument, layer: LayerSpec) -> Result<(), CadError> {
    let color = super::properties::layer_color(layer.color, layer.rgb)?;
    let mut l = Layer::with_color(layer.name, color);
    if let Some(w) = layer.lineweight {
        l.line_weight = w.native().map_err(CadError::invalid_args)?;
    }
    if let Some(name) = layer.linetype {
        l.line_type = super::properties::line_type(doc, &name).map_err(CadError::invalid_args)?;
    }
    if let Some(plot) = layer.plot {
        l.is_plottable = plot;
    }
    if let Some(tr) = layer.transparency {
        super::properties::apply_layer_transparency(doc, &mut l, tr)?;
    }
    l.handle = doc.allocate_handle();
    doc.layers
        .add(l)
        .map_err(|e| CadError::invalid_args(e.to_string()))?;
    Ok(())
}

pub(crate) const DEFAULT_STANDARD_FONT_FILE: &str = "simplex.shx";
pub(crate) const DEFAULT_STANDARD_BIGFONT_FILE: &str = "gbcbig.shx";

pub(crate) fn apply_default_standard_text_style(doc: &mut CadDocument) {
    if let Some(style) = doc.text_styles.get_mut("Standard") {
        style.font_file = DEFAULT_STANDARD_FONT_FILE.into();
        style.big_font_file = DEFAULT_STANDARD_BIGFONT_FILE.into();
    }
}

pub(crate) fn restore_default_standard_text_style_if_empty(doc: &mut CadDocument) {
    if let Some(style) = doc.text_styles.get_mut("Standard") {
        if style.font_file.trim().is_empty() && style.true_type_font.trim().is_empty() {
            style.font_file = DEFAULT_STANDARD_FONT_FILE.into();
            if style.big_font_file.trim().is_empty() {
                style.big_font_file = DEFAULT_STANDARD_BIGFONT_FILE.into();
            }
        }
    }
}

pub(super) fn register_text_styles(
    doc: &mut CadDocument,
    text_styles: &[TextStyleSpec],
) -> Result<bool, CadError> {
    let mut standard_font_set = false;
    for ts in text_styles {
        let name = ts.name.trim().to_string();
        if !valid_name(&name) {
            return Err(CadError::invalid_args(format!(
                "invalid text style name '{name}'"
            )));
        }
        if let Some(wf) = ts.width_factor {
            positive(wf, "text style width_factor").map_err(CadError::invalid_args)?;
        }
        let font_file = ts.font_file.as_deref().map(str::trim);
        if font_file == Some("") {
            return Err(CadError::invalid_args(format!(
                "text style '{name}': font_file must not be empty"
            )));
        }
        let update = |style: &mut TextStyle| {
            if let Some(font) = font_file {
                style.font_file = font.into();
            }
            if let Some(bigfont) = &ts.bigfont_file {
                style.big_font_file = bigfont.trim().into();
            }
            if let Some(wf) = ts.width_factor {
                style.width_factor = wf;
            }
        };
        if let Some(existing) = doc.text_styles.get_mut(&name) {
            if existing.xref_dependent
                || !existing.xref_block_record_handle.is_null()
                || name.contains('|')
            {
                return Err(CadError::invalid_args(format!(
                    "cannot modify xref-dependent text style '{name}'"
                )));
            }
            update(existing);
            standard_font_set |= name.eq_ignore_ascii_case("Standard")
                && (font_file.is_some() || ts.bigfont_file.is_some());
        } else {
            let mut style = TextStyle::new(&name);
            style.handle = doc.allocate_handle();
            update(&mut style);
            doc.text_styles
                .add(style)
                .map_err(|e| CadError::invalid_args(format!("text style '{name}': {e}")))?;
        }
    }
    Ok(standard_font_set)
}

fn apply_text_style_updates(
    doc: &mut CadDocument,
    font_file: Option<&str>,
    bigfont_file: Option<&str>,
    text_styles: &[TextStyleSpec],
) -> Result<bool, CadError> {
    if text_styles.len() > 128 {
        return Err(CadError::invalid_args("maximum 128 text styles"));
    }
    let mut standard_font_set = false;
    if let Some(style) = doc.text_styles.get_mut("Standard") {
        if let Some(f) = font_file {
            let trimmed = f.trim();
            if trimmed.is_empty() {
                return Err(CadError::invalid_args("font_file must not be empty"));
            }
            style.font_file = trimmed.into();
            standard_font_set = true;
        }
        if let Some(bf) = bigfont_file {
            style.big_font_file = bf.trim().into();
            standard_font_set = true;
        }
    }
    standard_font_set |= register_text_styles(doc, text_styles)?;
    Ok(standard_font_set)
}

pub(super) fn apply_text_styles(
    doc: &mut CadDocument,
    font_file: Option<&str>,
    bigfont_file: Option<&str>,
    text_styles: Vec<TextStyleSpec>,
) -> Result<(), CadError> {
    let standard_font_set =
        apply_text_style_updates(doc, font_file, bigfont_file, &text_styles)?;
    if !standard_font_set {
        apply_default_standard_text_style(doc);
    }
    Ok(())
}

pub(super) fn apply_edit_text_styles(
    doc: &mut CadDocument,
    font_file: Option<&str>,
    bigfont_file: Option<&str>,
    text_styles: Vec<TextStyleSpec>,
) -> Result<(), CadError> {
    let _ = apply_text_style_updates(doc, font_file, bigfont_file, &text_styles)?;
    Ok(())
}

pub(super) fn apply_model_view(
    doc: &mut CadDocument,
    [x0, y0, x1, y1]: [f64; 4],
    wipeout_frame: Option<i16>,
) {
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
    if let Some(frame_mode) = wipeout_frame {
        doc.set_wipeout_frame(frame_mode);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn standard_width_keeps_font_defaults_and_explicit_fonts_win() {
        let mut doc = new_document(None, "in", None, None).unwrap();
        let styles = serde_json::from_value(json!([
            {"name": " Standard ", "width_factor": 0.8},
            {"name": "Notes", "font_file": " txt.shx "},
            {"name": "Notes", "width_factor": 0.9}
        ]))
        .unwrap();
        apply_text_styles(&mut doc, None, None, styles).unwrap();
        let standard = doc.text_styles.get("Standard").unwrap();
        assert_eq!(standard.font_file, "simplex.shx");
        assert_eq!(standard.big_font_file, "gbcbig.shx");
        assert_eq!(standard.width_factor, 0.8);
        let notes = doc.text_styles.get("Notes").unwrap();
        assert_eq!(notes.font_file, "txt.shx");
        assert_eq!(notes.width_factor, 0.9);

        let override_font = serde_json::from_value(json!([
            {"name": "Standard", "font_file": " override.shx "}
        ]))
        .unwrap();
        apply_text_styles(&mut doc, Some("base.shx"), Some("big.shx"), override_font).unwrap();
        let standard = doc.text_styles.get("Standard").unwrap();
        assert_eq!(standard.font_file, "override.shx");
        assert_eq!(standard.big_font_file, "big.shx");
        assert!(apply_text_styles(&mut doc, Some(" "), None, vec![]).is_err());
    }
}
