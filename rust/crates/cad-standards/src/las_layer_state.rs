//! Native AutoCAD `.las` Layer State reader, serializer, importer, and validator
//! built directly on top of `acadrust::layer_state`.

use std::path::Path;

use acadrust::layer_state::{LayerState, LayerStateLayer, LayerStateMask};
use acadrust::{CadDocument, Color, Handle, LineWeight, Transparency};
use serde::{Deserialize, Serialize};

use crate::StandardsError;

/// JSON-serializable summary of one layer entry in a [`LayerState`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerStateLayerInfo {
    pub layer_name: String,
    pub off: bool,
    pub frozen: bool,
    pub locked: bool,
    pub plottable: bool,
    pub new_viewport_frozen: bool,
    pub aci_color: i16,
    pub true_color_rgb: Option<[u8; 3]>,
    pub line_type: String,
    pub line_weight_value: i16,
    pub plot_style: String,
    pub transparency_alpha: Option<u8>,
}

/// JSON-serializable summary of an `acadrust::layer_state::LayerState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerStateSummary {
    pub name: String,
    pub description: String,
    pub hidden: bool,
    pub current_layer: String,
    pub mask_bits: u32,
    pub layers: Vec<LayerStateLayerInfo>,
}

/// One property mismatch detected when validating a live `CadDocument` against a `LayerState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerStateDiffItem {
    pub layer_name: String,
    pub property: String,
    pub expected_state: String,
    pub current_state: String,
}

/// Result of validating a document's live layer table against a saved or imported `.las` state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerStateValidationReport {
    pub state_name: String,
    pub missing_layers: Vec<String>,
    pub mismatches: Vec<LayerStateDiffItem>,
    pub matches: bool,
}

/// Extract all native layer states stored inside `doc` (`ACAD_LAYERSTATES` dictionary)
/// via `CadDocument::layer_states`.
pub fn extract_document_layer_states(doc: &CadDocument) -> Vec<LayerStateSummary> {
    doc.layer_states().into_iter().map(state_to_summary).collect()
}

/// Convert an `acadrust::layer_state::LayerState` into a serializable [`LayerStateSummary`].
pub fn state_to_summary(state: LayerState) -> LayerStateSummary {
    LayerStateSummary {
        name: state.name,
        description: state.description,
        hidden: state.hidden,
        current_layer: state.current_layer,
        mask_bits: state.mask.bits(),
        layers: state
            .layers
            .into_iter()
            .map(|l| LayerStateLayerInfo {
                layer_name: l.layer_name,
                off: l.off,
                frozen: l.frozen,
                locked: l.locked,
                plottable: l.plottable,
                new_viewport_frozen: l.new_viewport_frozen,
                aci_color: l.color.approximate_index(),
                true_color_rgb: l.color.true_color_rgb().map(|(r, g, b)| [r, g, b]),
                line_type: l.line_type,
                line_weight_value: l.line_weight.value(),
                plot_style: l.plot_style,
                transparency_alpha: l.transparency.and_then(|t| t.explicit_alpha()),
            })
            .collect(),
    }
}

/// Read an AutoCAD `.las` layer state file from disk (supports UTF-8 and UTF-16LE/BE BOM).
pub fn read_las_file(path: impl AsRef<Path>) -> Result<LayerState, StandardsError> {
    let bytes = crate::read_side_file(path.as_ref())?;
    let text = decode_text_with_bom(&bytes)?;
    parse_las_str(&text)
}

/// Parse an AutoCAD `.las` ASCII/UTF-8 DXF-group-code stream into an
/// `acadrust::layer_state::LayerState`.
pub fn parse_las_str(content: &str) -> Result<LayerState, StandardsError> {
    let raw_lines: Vec<&str> = content
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .collect();

    // Pair (code, value) lines. Skip leading blank lines.
    let mut pairs: Vec<(i32, String)> = Vec::new();
    let mut idx = 0usize;
    while idx < raw_lines.len() {
        let code_line = raw_lines[idx].trim();
        if code_line.is_empty() {
            idx += 1;
            continue;
        }
        // Some AutoCAD .las files begin with "AcDbLayerState" banner before code pairs.
        if pairs.is_empty() && code_line.eq_ignore_ascii_case("AcDbLayerState") {
            idx += 1;
            continue;
        }
        let code = code_line.parse::<i32>().map_err(|_| {
            StandardsError::Parse(format!(
                "invalid .las group code at line {}: '{}'",
                idx + 1,
                code_line
            ))
        })?;
        let val = raw_lines
            .get(idx + 1)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        pairs.push((code, val));
        idx += 2;
    }

    if pairs.is_empty() {
        return Err(StandardsError::Parse("empty .las layer state file".into()));
    }

    let mut name = String::new();
    let mut description = String::new();
    let mut mask = LayerStateMask::ALL;
    let mut hidden = false;
    let mut current_layer = String::new();
    let mut layers: Vec<LayerStateLayer> = Vec::new();
    let mut cur_layer: Option<LayerStateLayer> = None;
    let mut in_layers = false;

    for (code, val) in pairs {
        if code == 8 {
            if let Some(finished) = cur_layer.take() {
                layers.push(finished);
            }
            in_layers = true;
            cur_layer = Some(LayerStateLayer {
                layer_handle: Handle::NULL,
                layer_name: val,
                off: false,
                frozen: false,
                locked: false,
                plottable: true,
                new_viewport_frozen: false,
                color: Color::WHITE,
                color_name: None,
                book_name: None,
                line_type: "Continuous".to_string(),
                line_weight: LineWeight::Default,
                plot_style: String::new(),
                transparency: None,
            });
            continue;
        }

        if !in_layers {
            match code {
                1 => {
                    if name.is_empty() {
                        name = val;
                    }
                }
                91 => {
                    if let Ok(bits) = val.parse::<i64>() {
                        mask = LayerStateMask::from_bits(bits as u32);
                    }
                }
                301 => description = val,
                290 => hidden = val == "1" || val.eq_ignore_ascii_case("true"),
                302 => current_layer = val,
                _ => {}
            }
        } else if let Some(layer) = cur_layer.as_mut() {
            match code {
                90 => {
                    if let Ok(flags) = val.parse::<i32>() {
                        layer.off = flags & 0x01 != 0;
                        layer.frozen = flags & 0x02 != 0;
                        layer.locked = flags & 0x04 != 0;
                        layer.plottable = flags & 0x08 != 0;
                        layer.new_viewport_frozen = flags & 0x10 != 0;
                    }
                }
                62 => {
                    if let Ok(aci) = val.parse::<i16>() {
                        if aci < 0 {
                            layer.off = true;
                        }
                        if !layer.color.is_true_color() {
                            layer.color = Color::from_index(aci.abs());
                        }
                    }
                }
                92 | 420 => {
                    if let Ok(tc) = val.parse::<i32>() {
                        layer.color = Color::from_true_color_value(tc);
                    }
                }
                370 => {
                    if let Ok(lw) = val.parse::<i16>() {
                        layer.line_weight = LineWeight::from_value(lw);
                    }
                }
                6 => layer.line_type = val,
                2 | 1 => layer.plot_style = val,
                440 => {
                    if let Ok(alpha) = val.parse::<u32>() {
                        layer.transparency = Transparency::from_layer_alpha_value(alpha);
                    }
                }
                300 => {
                    if let Some((book, cname)) = val.split_once('$') {
                        layer.book_name = Some(book.to_string());
                        layer.color_name = Some(cname.to_string());
                    } else if !val.is_empty() {
                        layer.color_name = Some(val);
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(finished) = cur_layer.take() {
        layers.push(finished);
    }

    if name.is_empty() {
        name = "Unnamed".to_string();
    }

    Ok(LayerState {
        name,
        description,
        mask,
        hidden,
        current_layer,
        layers,
    })
}

/// Serialize an `acadrust::layer_state::LayerState` into standard AutoCAD `.las` text format.
pub fn serialize_las(state: &LayerState) -> String {
    let mut out = String::new();
    let mut push = |code: i32, val: &str| {
        out.push_str(&format!("{code}\n{val}\n"));
    };

    push(0, "LAYERSTATEDICTIONARY");
    push(0, "LAYERSTATE");
    push(1, &state.name);
    push(91, &(state.mask.bits() as i32).to_string());
    push(301, &state.description);
    push(290, if state.hidden { "1" } else { "0" });
    push(302, &state.current_layer);

    for layer in &state.layers {
        push(8, &layer.layer_name);
        let mut flags = 0i32;
        if layer.off {
            flags |= 0x01;
        }
        if layer.frozen {
            flags |= 0x02;
        }
        if layer.locked {
            flags |= 0x04;
        }
        if layer.plottable {
            flags |= 0x08;
        }
        if layer.new_viewport_frozen {
            flags |= 0x10;
        }
        push(90, &flags.to_string());
        let aci = layer.color.approximate_index();
        let signed_aci = if layer.off { -aci.abs() } else { aci.abs() };
        push(62, &signed_aci.to_string());
        if let Some(tc) = layer.color.to_true_color_value() {
            push(92, &tc.to_string());
        }
        push(370, &layer.line_weight.value().to_string());
        push(6, &layer.line_type);
        if !layer.plot_style.is_empty() {
            push(2, &layer.plot_style);
        }
        if let Some(tr) = layer.transparency {
            if let Some(alpha) = tr.explicit_alpha() {
                let packed = 0x0200_0000u32 | u32::from(255u8.saturating_sub(alpha));
                push(440, &packed.to_string());
            }
        }
    }

    out
}

/// Store a parsed `.las` [`LayerState`] in `doc` via `CadDocument::store_layer_state`
/// and optionally restore it immediately via `CadDocument::restore_layer_state`.
///
/// Ensures matching layers in `doc.layers` carry allocated non-null handles so
/// `acadrust::layer_state` XRecord handle references resolve cleanly on both
/// loaded and programmatically constructed documents.
pub fn import_las_into_document(
    doc: &mut CadDocument,
    mut state: LayerState,
    restore: bool,
) -> (Handle, Option<usize>) {
    // Ensure layers referenced by the state have non-null handles in `doc.layers`.
    let names_to_check: Vec<String> = state.layers.iter().map(|l| l.layer_name.clone()).collect();
    for layer_name in &names_to_check {
        let needs_handle = doc
            .layers
            .iter()
            .find(|l| l.name.eq_ignore_ascii_case(layer_name))
            .is_some_and(|l| l.handle.is_null());
        if needs_handle {
            let new_h = doc.allocate_handle();
            if let Some(layer) = doc
                .layers
                .iter_mut()
                .find(|l| l.name.eq_ignore_ascii_case(layer_name))
            {
                layer.handle = new_h;
            }
        }
    }
    for saved in &mut state.layers {
        if saved.layer_handle.is_null() {
            if let Some(layer) = doc
                .layers
                .iter()
                .find(|l| l.name.eq_ignore_ascii_case(&saved.layer_name))
            {
                saved.layer_handle = layer.handle;
            }
        }
    }

    let name = state.name.clone();
    let handle = doc.store_layer_state(state);
    let restored = if restore {
        doc.restore_layer_state(&name)
    } else {
        None
    };
    (handle, restored)
}

/// Validate the live `doc.layers` table against a target [`LayerState`], checking
/// every layer property enabled in `expected.mask`.
pub fn validate_document_against_layer_state(
    doc: &CadDocument,
    expected: &LayerState,
) -> LayerStateValidationReport {
    let mut missing_layers = Vec::new();
    let mut mismatches = Vec::new();
    let mask = expected.mask;

    for target in &expected.layers {
        let Some(actual) = doc
            .layers
            .iter()
            .find(|l| l.name.eq_ignore_ascii_case(&target.layer_name))
        else {
            missing_layers.push(target.layer_name.clone());
            continue;
        };

        if mask.contains(LayerStateMask::ON) && actual.flags.off != target.off {
            mismatches.push(LayerStateDiffItem {
                layer_name: actual.name.clone(),
                property: "off".to_string(),
                expected_state: target.off.to_string(),
                current_state: actual.flags.off.to_string(),
            });
        }
        if mask.contains(LayerStateMask::FROZEN) && actual.flags.frozen != target.frozen {
            mismatches.push(LayerStateDiffItem {
                layer_name: actual.name.clone(),
                property: "frozen".to_string(),
                expected_state: target.frozen.to_string(),
                current_state: actual.flags.frozen.to_string(),
            });
        }
        if mask.contains(LayerStateMask::LOCKED) && actual.flags.locked != target.locked {
            mismatches.push(LayerStateDiffItem {
                layer_name: actual.name.clone(),
                property: "locked".to_string(),
                expected_state: target.locked.to_string(),
                current_state: actual.flags.locked.to_string(),
            });
        }
        if mask.contains(LayerStateMask::PLOT) && actual.is_plottable != target.plottable {
            mismatches.push(LayerStateDiffItem {
                layer_name: actual.name.clone(),
                property: "plottable".to_string(),
                expected_state: target.plottable.to_string(),
                current_state: actual.is_plottable.to_string(),
            });
        }
        if mask.contains(LayerStateMask::COLOR)
            && actual.color.approximate_index() != target.color.approximate_index()
        {
            mismatches.push(LayerStateDiffItem {
                layer_name: actual.name.clone(),
                property: "color".to_string(),
                expected_state: format!("ACI {}", target.color.approximate_index()),
                current_state: format!("ACI {}", actual.color.approximate_index()),
            });
        }
        if mask.contains(LayerStateMask::LINE_TYPE)
            && !target.line_type.is_empty()
            && !actual.line_type.eq_ignore_ascii_case(&target.line_type)
        {
            mismatches.push(LayerStateDiffItem {
                layer_name: actual.name.clone(),
                property: "line_type".to_string(),
                expected_state: target.line_type.clone(),
                current_state: actual.line_type.clone(),
            });
        }
        if mask.contains(LayerStateMask::LINE_WEIGHT)
            && actual.line_weight.value() != target.line_weight.value()
        {
            mismatches.push(LayerStateDiffItem {
                layer_name: actual.name.clone(),
                property: "line_weight".to_string(),
                expected_state: target.line_weight.value().to_string(),
                current_state: actual.line_weight.value().to_string(),
            });
        }
    }

    let matches = missing_layers.is_empty() && mismatches.is_empty();
    LayerStateValidationReport {
        state_name: expected.name.clone(),
        missing_layers,
        mismatches,
        matches,
    }
}

fn decode_text_with_bom(bytes: &[u8]) -> Result<String, StandardsError> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8(bytes[3..].to_vec())
            .map_err(|e| StandardsError::Parse(format!("invalid UTF-8 .las: {e}")));
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16(&units)
            .map_err(|e| StandardsError::Parse(format!("invalid UTF-16LE .las: {e}")));
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16(&units)
            .map_err(|e| StandardsError::Parse(format!("invalid UTF-16BE .las: {e}")));
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Ok(s.to_string());
    }
    // Fallback for legacy Chinese AutoCAD .las files encoded in GBK/GB18030
    let (decoded, _, had_errors) = encoding_rs::GB18030.decode(bytes);
    if !had_errors {
        return Ok(decoded.into_owned());
    }
    Ok(String::from_utf8_lossy(bytes).into_owned())
}
