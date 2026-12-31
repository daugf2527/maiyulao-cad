//! The shape files behind complex linetypes and `SHAPE` objects.
//!
//! Drawing and the missing-font report resolve a shape through the same [`ShapeRef`], so a shape
//! whose file is missing is reported unless its built-in outline is drawn (#803). The report does
//! not name every placeholder: a file without the shape, a `SHAPE` without a style and the objects
//! of an xref only show up as unsupported when they are drawn.

use crate::builtin_shx::{builtin_covers_shape, builtin_shape_number, decode_builtin_ltype_shape};
use crate::{ShxFontRegistry, ShxStroke};
use acadrust::{
    entities::{EntityCommon, Shape},
    objects::KnownXRecordKind,
    tables::{linetype::LineTypeComplexContent, DimStyle, LineType, LineTypeComplexData},
    xdata::ExtendedData,
    CadDocument, EntityType, Handle, TextStyle,
};
use std::collections::{HashMap, HashSet};

/// Whether a table record came with an xref. Not every writer sets the flag.
fn from_xref(flag: bool, name: &str) -> bool {
    flag || name.contains('|')
}

fn style_by_handle(doc: &CadDocument, handle: Handle) -> Option<&TextStyle> {
    doc.text_styles
        .iter()
        .find(|style| !handle.is_null() && style.handle == handle)
}

/// A shape as a linetype element or a `SHAPE` object asks for it.
pub struct ShapeRef<'a> {
    /// The styles that can name its file; empty when the reference cannot be resolved.
    styles: Vec<&'a TextStyle>,
    number: i32,
    name: &'a str,
}

impl<'a> ShapeRef<'a> {
    pub fn of_linetype_mark(
        doc: &'a CadDocument,
        mark: &LineTypeComplexData,
        shape_number: i16,
    ) -> Self {
        Self {
            styles: style_by_handle(doc, mark.style_handle).into_iter().collect(),
            number: shape_number.into(),
            name: "",
        }
    }

    /// A DWG gives the style and the number of the shape. A DXF only gives its name, which any
    /// shape file of the drawing can hold.
    pub fn of_entity(doc: &'a CadDocument, shape: &'a Shape) -> Self {
        let handle = shape.style_handle.unwrap_or(Handle::NULL);
        let styles = if !handle.is_null() || !shape.style_name.is_empty() {
            style_by_handle(doc, handle)
                .or_else(|| doc.text_styles.get(&shape.style_name))
                .into_iter()
                .collect()
        } else if shape.shape_number <= 0 {
            let is_shape_file = |style: &&TextStyle| style.is_shape_file || style.name.is_empty();
            doc.text_styles.iter().filter(is_shape_file).collect()
        } else {
            Vec::new()
        };
        Self {
            styles,
            number: shape.shape_number,
            name: shape.shape_name.trim(),
        }
    }

    /// The strokes from the shape's own file, or its built-in outline.
    pub fn strokes(&self, registry: Option<&ShxFontRegistry>, scale: f64) -> Option<Vec<ShxStroke>> {
        registry
            .and_then(|registry| self.loaded_strokes(registry, scale))
            .or_else(|| decode_builtin_ltype_shape(self.builtin_number()?, scale))
            .map(|glyph| glyph.polylines)
    }

    fn loaded_strokes(
        &self,
        registry: &ShxFontRegistry,
        scale: f64,
    ) -> Option<crate::ShxGlyphStrokes> {
        self.styles
            .iter()
            .filter_map(|style| registry.get(&style.font_file))
            .find_map(|font| {
                let code = if self.number > 0 {
                    u16::try_from(self.number).ok()?
                } else {
                    font.code_by_name(self.name)?
                };
                font.decode_glyph(code, scale, 1.0)
            })
    }

    /// The number of the built-in outline that is this very shape.
    fn builtin_number(&self) -> Option<i16> {
        let number = if self.number > 0 {
            i16::try_from(self.number).ok()?
        } else {
            builtin_shape_number(self.name)?
        };
        let covered = |style: &&TextStyle| builtin_covers_shape(&style.font_file, number);
        (!self.styles.is_empty() && self.styles.iter().all(covered)).then_some(number)
    }
}

/// The styles whose fonts complex linetypes and `SHAPE` objects draw with.
#[derive(Default)]
pub(crate) struct SymbolStyles<'a> {
    needed: Vec<&'a TextStyle>,
    /// A reference leads to no style, so any style can be the one.
    pub(crate) unresolved: bool,
}

impl<'a> SymbolStyles<'a> {
    pub(crate) fn of_linetypes(doc: &'a CadDocument) -> Self {
        let mut symbols = Self::default();
        let marks = referenced_complex_linetypes(doc)
            .into_iter()
            .flat_map(|linetype| &linetype.elements)
            .filter_map(|element| element.complex.as_ref());
        for mark in marks {
            match &mark.content {
                LineTypeComplexContent::Shape { shape_number } => {
                    symbols.add_shape(ShapeRef::of_linetype_mark(doc, mark, *shape_number));
                }
                LineTypeComplexContent::Text { .. } => {
                    symbols.add(style_by_handle(doc, mark.style_handle).into_iter().collect());
                }
            }
        }
        symbols
    }

    pub(crate) fn add_shape(&mut self, shape: ShapeRef<'a>) {
        if shape.builtin_number().is_none() {
            self.add(shape.styles);
        }
    }

    fn add(&mut self, styles: Vec<&'a TextStyle>) {
        self.unresolved |= styles.is_empty();
        for style in styles {
            if !self.need(style) {
                self.needed.push(style);
            }
        }
    }

    pub(crate) fn need(&self, style: &TextStyle) -> bool {
        self.needed.iter().any(|needed| std::ptr::eq(*needed, style))
    }

    /// Text finds its style by name and a shape file has none, so only the references collected
    /// here can need it. The `SHAPE` objects of an xref are not in this document, so its shape
    /// files stay in question.
    pub(crate) fn rule_out(&self, style: &TextStyle) -> bool {
        let only_shapes = style.is_shape_file && style.name.is_empty() && !style.xref_dependent;
        only_shapes && !self.unresolved && !self.need(style)
    }
}

/// Complex linetypes that some object can be drawn with. A definition alone draws nothing.
fn referenced_complex_linetypes(doc: &CadDocument) -> Vec<&LineType> {
    let mut complex: Vec<_> = doc.line_types.iter().filter(|lt| lt.is_complex()).collect();
    if complex.is_empty() {
        return complex;
    }
    let mut used = LinetypeUse::new(doc);
    used.add_tables();
    for entity in doc.entities() {
        used.add_entity(entity);
    }
    // The objects of an xref are not in this document.
    complex.retain(|lt| {
        used.unknown
            || from_xref(lt.xref_dependent, &lt.name)
            || used.names.contains(&lt.name.to_ascii_lowercase())
    });
    complex
}

struct LinetypeUse<'a> {
    doc: &'a CadDocument,
    by_handle: HashMap<Handle, &'a str>,
    names: HashSet<String>,
    /// An object draws with linetypes that are not known here.
    unknown: bool,
}

impl<'a> LinetypeUse<'a> {
    fn new(doc: &'a CadDocument) -> Self {
        let named = |lt: &'a LineType| (lt.handle, lt.name.as_str());
        Self {
            doc,
            by_handle: doc.line_types.iter().map(named).collect(),
            names: HashSet::new(),
            unknown: false,
        }
    }

    fn add_name(&mut self, name: &str) {
        self.names.insert(name.to_ascii_lowercase());
    }

    fn add_handle(&mut self, handle: Handle) {
        if handle.is_null() {
            return;
        }
        match self.by_handle.get(&handle) {
            Some(name) => self.add_name(name),
            None => self.unknown = true,
        }
    }

    fn add_layer(&mut self, layer: &str) {
        if let Some(layer) = self.doc.layers.get(layer) {
            self.add_name(&layer.line_type);
        }
    }

    /// Linetypes that tables apply to objects: viewport overrides of layers, layers of xrefs,
    /// and the lines of dimension styles.
    fn add_tables(&mut self) {
        let doc = self.doc;
        for layer in doc.layers.iter() {
            if from_xref(layer.flags.xref_dependent, &layer.name) {
                self.add_name(&layer.line_type);
            }
            let kind = KnownXRecordKind::LayerViewportLinetypeOverride;
            for (_, linetype) in doc.layer_viewport_overrides(layer.handle, kind) {
                match linetype.as_handle() {
                    Some(handle) => self.add_handle(handle),
                    None => self.unknown = true,
                }
            }
        }
        for dim_style in doc.dim_styles.iter() {
            self.add_dim_style(dim_style);
        }
    }

    fn add_dim_style(&mut self, style: &DimStyle) {
        for handle in [style.dimltex_handle, style.dimltex1_handle, style.dimltex2_handle] {
            self.add_handle(handle);
        }
    }

    fn add_common(&mut self, common: &EntityCommon) {
        let name = if !common.linetype.is_empty() {
            Some(common.linetype.as_str())
        } else {
            let handle = common.linetype_handle.unwrap_or(Handle::NULL);
            self.add_handle(handle);
            self.by_handle.get(&handle).copied()
        };
        match name {
            Some(name) if !name.eq_ignore_ascii_case("bylayer") => self.add_name(name),
            _ => self.add_layer(&common.layer),
        }
    }

    /// `ByBlock` objects and objects on layer 0 take the linetype or the layer of the object that
    /// holds their block.
    fn add_block_user(&mut self, common: &EntityCommon) {
        self.add_common(common);
        self.add_layer(&common.layer);
    }

    fn add_dimension_like(&mut self, common: &EntityCommon, overrides: &ExtendedData) {
        self.add_block_user(common);
        if let Some(style) = DimStyle::standard().with_overrides(overrides) {
            self.add_dim_style(&style);
        }
    }

    fn add_entity(&mut self, entity: &EntityType) {
        let common = entity.common();
        match entity {
            EntityType::Line(_) | EntityType::Arc(_) | EntityType::Circle(_)
            | EntityType::Point(_) | EntityType::Ellipse(_) | EntityType::Spline(_)
            | EntityType::LwPolyline(_) | EntityType::Polyline(_) | EntityType::Polyline2D(_)
            | EntityType::Polyline3D(_) | EntityType::Solid(_) | EntityType::Face3D(_)
            | EntityType::Hatch(_) | EntityType::Ray(_) | EntityType::XLine(_)
            | EntityType::Text(_) | EntityType::MText(_) | EntityType::AttributeEntity(_)
            | EntityType::AttributeDefinition(_) | EntityType::Shape(_)
            | EntityType::Viewport(_) => self.add_common(common),
            EntityType::Dimension(_) | EntityType::Leader(_) => {
                self.add_dimension_like(common, &common.extended_data);
            }
            // Linetypes of their own or of their style; a custom object can draw with any.
            EntityType::MLine(_) | EntityType::MultiLeader(_) | EntityType::Table(_)
            | EntityType::SectionSymbol(_) | EntityType::ViewBorder(_)
            | EntityType::Extended(_) | EntityType::Unknown(_) => self.unknown = true,
            // Block references, solids, images: all have only the common properties.
            _ => self.add_block_user(common),
        }
    }
}
