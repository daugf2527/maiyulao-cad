//! Color, linetype and lineweight as stored on an object, before ByLayer and ByBlock are
//! resolved. What `annotate --edit` can set is spelled the way it reads it. It cannot set RGB and
//! color book colors, `None`, or lineweights that are not standard ones.
use super::*;
use acadrust::types::LineWeight;
use acadrust::{Color, DxfVersion};
use cad_kernel::LayerState;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(untagged)]
pub enum OwnColor {
    Named(&'static str),
    Index(u8),
    Rgb([u8; 3]),
}

impl From<Color> for OwnColor {
    fn from(color: Color) -> Self {
        match color {
            Color::ByLayer => Self::Named("ByLayer"),
            Color::ByBlock | Color::Index(0) => Self::Named("ByBlock"),
            Color::None => Self::Named("None"),
            Color::Index(index) => Self::Index(index),
            Color::Rgb { r, g, b } => Self::Rgb([r, g, b]),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Hash, Serialize)]
#[serde(untagged)]
pub enum OwnLineweight {
    Named(&'static str),
    /// Hundredths of a millimetre.
    Hundredths(i16),
}

impl From<LineWeight> for OwnLineweight {
    fn from(weight: LineWeight) -> Self {
        match weight {
            LineWeight::ByLayer => Self::Named("ByLayer"),
            LineWeight::ByBlock => Self::Named("ByBlock"),
            LineWeight::Default => Self::Named("Default"),
            LineWeight::Value(hundredths) => Self::Hundredths(hundredths),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct OwnProperties<'a> {
    pub color: OwnColor,
    /// The color book entry, such as `RAL CLASSIC$RAL 3000`. `color` is then its RGB or ACI value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_name: Option<&'a str>,
    pub linetype: &'a str,
    pub lineweight: OwnLineweight,
}

impl<'a> OwnProperties<'a> {
    pub fn of(doc: &'a CadDocument, common: &'a EntityCommon) -> Self {
        // Drawings before AutoCAD 2000 have no lineweights. The DWG reader reports 0 for R13 and R14.
        let has_weight = doc.version > DxfVersion::AC1014;
        let weight = if has_weight { common.line_weight } else { LineWeight::ByLayer };
        Self {
            color: common.color.into(),
            color_name: common.color_name.as_deref().filter(|name| !name.is_empty()),
            linetype: linetype(doc, &common.linetype),
            lineweight: weight.into(),
        }
    }
}

/// Facts about the drawing that a reader of [`OwnProperties`] needs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DrawingProperties {
    pub linetypes: Vec<String>,
    /// `$LWDISPLAY`: whether the drawing shows lineweights on screen.
    pub lineweight_display: bool,
}

impl DrawingProperties {
    pub(super) fn of(doc: &CadDocument) -> Self {
        let mut seen = HashSet::new();
        let names = doc.line_types.iter().map(|l| linetype(doc, &l.name));
        Self {
            linetypes: names.filter(|name| seen.insert(*name)).map(str::to_owned).collect(),
            lineweight_display: doc.header.lineweight_display,
        }
    }
}

/// The name as the linetype table spells it. An object without one follows its layer.
fn linetype<'a>(doc: &'a CadDocument, name: &'a str) -> &'a str {
    if name.is_empty() {
        return "ByLayer";
    }
    ["ByLayer", "ByBlock"]
        .into_iter()
        .find(|fixed| name.eq_ignore_ascii_case(fixed))
        .unwrap_or_else(|| doc.line_types.get(name).map_or(name, |l| l.name.as_str()))
}

/// The linetype that a top-level object is drawn with, spelled as in the linetype table.
/// ByBlock has no block to follow there, and draws like Continuous.
pub fn effective_linetype<'a>(
    doc: &'a CadDocument,
    common: &'a EntityCommon,
    layer: Option<&'a LayerState>,
) -> &'a str {
    let own = linetype(doc, &common.linetype);
    let name = match (own, layer) {
        ("ByLayer", Some(layer)) => linetype(doc, &layer.linetype),
        _ => own,
    };
    match name {
        "ByLayer" | "ByBlock" => linetype(doc, "Continuous"),
        name => name,
    }
}

/// The values of the object with this handle. `path` is the row's INSERT path: attributes are
/// stored in their INSERT, not among the entities of the document.
pub(super) fn read_own<'a>(
    doc: &'a CadDocument,
    handle: u64,
    path: &[String],
) -> Option<OwnProperties<'a>> {
    let handle = Handle::new(handle);
    let common = match doc.get_entity(handle) {
        Some(entity) => entity.common(),
        None => attribute(doc, handle, path)?,
    };
    Some(OwnProperties::of(doc, common))
}

fn attribute<'a>(
    doc: &'a CadDocument,
    handle: Handle,
    path: &[String],
) -> Option<&'a EntityCommon> {
    // "2A", or "2A[1,0]" for a cell of an array.
    let owner = path.last()?.split('[').next()?;
    let owner = Handle::new(u64::from_str_radix(owner, 16).ok()?);
    let insert = cad_kernel::as_insert(doc.get_entity(owner)?)?;
    let attribute = insert.attributes.iter().find(|a| a.common.handle == handle)?;
    Some(&attribute.common)
}

/// An INSERT row, with the values stored on that INSERT when they were asked for.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct InstanceRow<'a> {
    #[serde(flatten)]
    pub(super) row: &'a BlockInstanceRow,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) own: Option<OwnProperties<'a>>,
}

impl std::ops::Deref for InstanceRow<'_> {
    type Target = BlockInstanceRow;
    fn deref(&self) -> &Self::Target {
        self.row
    }
}
