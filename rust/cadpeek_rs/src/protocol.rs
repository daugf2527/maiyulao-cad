//! Kernel-level CAD protocol decoders for proprietary proxy DXF group codes and
//! AutoCAD `TOLERANCE` (GD&T Feature Control Frame) formatting strings.
//!
//! Kept strictly inside the kernel layer so `lib.rs`, `scene_ir.rs`, and `rich_ir/`
//! never import back into vertical `domains/*` modules (preserving one-way dependency flow).

use acadrust::entities::ExtendedEntityData;
use acadrust::EntityType;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

// ===========================================================================
// 1. Custom Proxy DXF Group-Code Geometry Decoder (TCH_* / TDb*)
// ===========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TarchEntityKind {
    Axis,
    Wall,
    Opening,
    Column,
    Elevation,
    Text,
    Pipe,
    PipeFitting,
    Equipment,
    Dimension,
    Symbol,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TarchDecodedEntity {
    pub handle: String,
    pub dxf_class: String,
    pub kind: TarchEntityKind,
    pub layer: String,
    pub has_proxy_graphics: bool,
    #[serde(skip)]
    pub decoded_from: &'static str,
    pub experimental_heuristic: bool,
    pub start: Option<[f64; 2]>,
    pub end: Option<[f64; 2]>,
    pub center: Option<[f64; 2]>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub thickness: Option<f64>,
    pub rotation_deg: Option<f64>,
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, Option<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_items: Vec<String>,
    /// Ordered polyline vertices for linear objects (pipes). Populated only after the
    /// class layout and point ordering have been validated against network connectivity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<[f64; 2]>,
}

impl TarchDecodedEntity {
    pub(crate) fn outline(&self) -> Option<CustomOutline> {
        crate::ensure_domain_hooks_registered();
        CUSTOM_OUTLINE.get()?(self)
    }

    /// Parameters and anchors decoded from DXF are already in drawing units.
    pub fn bbox_2d_scaled(&self, _unit_scale: f64) -> Option<(f64, f64, f64, f64)> {
        let mut acc: Option<(f64, f64, f64, f64)> = None;
        let mut fold = |pts: &[[f64; 2]]| {
            for &[px, py] in pts {
                acc = Some(match acc {
                    Some((x0, y0, x1, y1)) => (x0.min(px), y0.min(py), x1.max(px), y1.max(py)),
                    None => (px, py, px, py),
                });
            }
        };
        if let Some(outline) = self.outline() {
            fold(&outline.points);
        }
        // Decoded point sequences (pipe runs, multileader leader paths) contribute
        // to the frame even when the entity has no proxy graphics or outline;
        // otherwise auto-framing crops leader lines that reach past the text box.
        fold(&self.points);
        acc
    }

    /// Compute a conservative 2D world bounding box for this decoded custom entity.
    pub fn bbox_2d(&self) -> Option<(f64, f64, f64, f64)> {
        self.bbox_2d_scaled(1.0)
    }
}

pub(crate) struct CustomOutline {
    pub points: Vec<[f64; 2]>,
    pub closed: bool,
    pub width_mul: f32,
}
type OutlineFn = fn(&TarchDecodedEntity) -> Option<CustomOutline>;
static CUSTOM_OUTLINE: std::sync::OnceLock<OutlineFn> = std::sync::OnceLock::new();
pub(crate) fn register_custom_outline(f: OutlineFn) {
    let _ = CUSTOM_OUTLINE.set(f);
}

/// The custom-object enabler registry through which every production decode
/// dispatches. Kernel modules treat it as an opaque plugin-api facade; the
/// concrete enabler set is registered once by the domain layer, so there is a
/// single dispatch path and no parallel hook wiring.
static ENABLER_REGISTRY: std::sync::OnceLock<cad_plugin_api::EnablerRegistry> =
    std::sync::OnceLock::new();

pub fn register_enabler_registry(reg: cad_plugin_api::EnablerRegistry) {
    let _ = ENABLER_REGISTRY.set(reg);
}

fn enabler_registry() -> Option<&'static cad_plugin_api::EnablerRegistry> {
    if cad_kernel::domain_lexicons_disabled() {
        return None;
    }
    crate::ensure_domain_hooks_registered();
    ENABLER_REGISTRY.get()
}

/// Hydrate the rich kernel decode record an enabler embeds in its output under
/// the `tarch_rich` semantic key.
fn hydrate_rich_decode(out: &cad_plugin_api::EnablerOutput) -> Option<TarchDecodedEntity> {
    let v = out.semantic_props.get("tarch_rich")?;
    serde_json::from_value(v.clone()).ok()
}

fn parse_f64_code(codes: &[(i32, String)], target: i32) -> Option<f64> {
    codes
        .iter()
        .find(|(c, _)| *c == target)
        .and_then(|(_, v)| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

fn parse_str_code(codes: &[(i32, String)], targets: &[i32]) -> Option<String> {
    for &t in targets {
        if let Some((_, v)) = codes.iter().find(|(c, v)| *c == t && !v.trim().is_empty()) {
            let trimmed = v.trim();
            if t == 100 || trimmed.starts_with("AcDb") || trimmed.starts_with("TDb") {
                continue;
            }
            return Some(trimmed.to_string());
        }
    }
    None
}

pub fn decode_from_dxf_codes(
    handle: String,
    dxf_class: String,
    kind: TarchEntityKind,
    layer: String,
    has_proxy_graphics: bool,
    codes: &[(i32, String)],
    _unit_scale: f64,
) -> Option<TarchDecodedEntity> {
    let p0 = match (parse_f64_code(codes, 10), parse_f64_code(codes, 20)) {
        (Some(x), Some(y)) => Some([x, y]),
        _ => None,
    };
    let p1 = match (parse_f64_code(codes, 11), parse_f64_code(codes, 21)) {
        (Some(x), Some(y)) => Some([x, y]),
        _ => None,
    };
    let w = parse_f64_code(codes, 40).or_else(|| parse_f64_code(codes, 41));
    let h = parse_f64_code(codes, 41).or_else(|| parse_f64_code(codes, 42));
    let thickness = parse_f64_code(codes, 43)
        .or_else(|| parse_f64_code(codes, 40));
    let rotation_deg = parse_f64_code(codes, 50);
    let label = parse_str_code(codes, &[1, 300, 301, 302, 2]);

    if p0.is_none() && p1.is_none() && label.is_none() {
        return None;
    }

    let (start, end, center) = match kind {
        TarchEntityKind::Axis | TarchEntityKind::Wall => (p0, p1, None),
        TarchEntityKind::Opening | TarchEntityKind::Column | TarchEntityKind::Elevation => {
            (None, None, p0)
        }
        TarchEntityKind::Text
        | TarchEntityKind::Pipe
        | TarchEntityKind::PipeFitting
        | TarchEntityKind::Equipment
        | TarchEntityKind::Dimension
        | TarchEntityKind::Symbol
        | TarchEntityKind::Other => (p0, p1, p0),
    };

    Some(TarchDecodedEntity {
        handle,
        dxf_class,
        kind,
        layer,
        has_proxy_graphics,
        decoded_from: "dxf_group_codes",
        experimental_heuristic: false,
        start,
        end,
        center,
        width: w,
        height: h,
        thickness,
        rotation_deg,
        label,
        properties: BTreeMap::new(),
        text_items: Vec::new(),
        points: Vec::new(),
    })
}

/// Deterministically decode a single custom (`TCH_*` / `TDb*`) entity from DXF group codes
/// (`Unknown.raw_dxf_codes` or `Extended(Proxy).dxf_data`) for kernel SceneIR/normalize use.
pub fn decode_single_tarch_dxf_entity(ent: &EntityType) -> Option<TarchDecodedEntity> {
    decode_single_tarch_dxf_entity_scaled(ent, 1.0)
}

/// Scale-aware variant: `dim_scale` is the drawing's own $DIMSCALE. Raw-family
/// multileader heights are stored as paper millimetres and must be scaled by it;
/// every other decode path is scale-independent, so passing 1.0 only affects
/// those raw-family multileaders.
pub fn decode_single_tarch_dxf_entity_scaled(
    ent: &EntityType,
    dim_scale: f64,
) -> Option<TarchDecodedEntity> {
    let reg = enabler_registry()?;
    let handle = format!("{:X}", ent.common().handle.value());
    let layer = ent.common().layer.clone();
    let (dxf_name, view) = match ent {
        EntityType::Unknown(u) => {
            let view = cad_plugin_api::CustomEntityRawView {
                handle: ent.common().handle.value(),
                dxf_name: u.dxf_name.clone(),
                cpp_class_name: String::new(),
                layer,
                raw_bytes: u.raw_dwg_data.clone().unwrap_or_default(),
                dxf_codes: u.raw_dxf_codes.clone().unwrap_or_default(),
                dim_scale: Some(dim_scale),
                entity_mode: u.common.entity_mode,
                ..Default::default()
            };
            (u.dxf_name.clone(), view)
        }
        EntityType::Extended(ext) => {
            let ExtendedEntityData::Proxy(p) = &ext.data else {
                return None;
            };
            let has_gfx = !p.graphics.records.is_empty() && p.graphics.bit_count > 0;
            if has_gfx || p.dxf_data.is_empty() {
                return None;
            }
            let view = cad_plugin_api::CustomEntityRawView {
                handle: ent.common().handle.value(),
                dxf_name: p.dxf_subclass.clone(),
                cpp_class_name: String::new(),
                layer,
                dxf_codes: p.dxf_data.clone(),
                dim_scale: Some(dim_scale),
                entity_mode: ext.common.entity_mode,
                ..Default::default()
            };
            (p.dxf_subclass.clone(), view)
        }
        _ => return None,
    };
    let enabler = reg.lookup(&dxf_name, "")?;
    let out = enabler.decode_entity(&view);
    let mut dec = hydrate_rich_decode(&out)?;
    dec.handle = handle;
    dec.decoded_from = match out.semantic_props.get("decoded_from").and_then(|v| v.as_str()) {
        Some("dxf_group_codes") => "dxf_group_codes",
        _ => "dwg_binary_payload",
    };
    Some(dec)
}

// ===========================================================================
// 2. GD&T Feature Control Frame Parser (ASME Y14.5 / ISO 1101 / `TOLERANCE`)
// ===========================================================================

#[derive(Debug, Clone, Serialize)]
pub struct GdtRow {
    pub characteristic: String,
    pub symbol: String,
    pub diameter_zone: bool,
    pub tolerance_value: Option<f64>,
    pub raw_tolerance: String,
    pub material_modifier: Option<String>,
    pub datums: Vec<String>,
}

fn map_gdt_char_symbol(ch: char) -> Option<(&'static str, &'static str)> {
    match ch {
        'a' | '∠' => Some(("angularity", "∠")),
        'b' | '⊥' => Some(("perpendicularity", "⊥")),
        'c' | '⏥' => Some(("flatness", "⏥")),
        'd' | '⌓' => Some(("profile_of_a_surface", "⌓")),
        'e' | '○' => Some(("circularity", "○")),
        'f' | '∥' => Some(("parallelism", "∥")),
        'g' | '⌭' => Some(("cylindricity", "⌭")),
        'h' | '↗' => Some(("circular_runout", "↗")),
        'i' | '≡' => Some(("symmetry", "≡")),
        'j' | '⌖' => Some(("position", "⌖")),
        'k' | '⌒' => Some(("profile_of_a_line", "⌒")),
        'r' | '◎' => Some(("concentricity", "◎")),
        't' | '⌰' => Some(("total_runout", "⌰")),
        'u' | '⏤' => Some(("straightness", "⏤")),
        _ => None,
    }
}

fn decode_gdt_modifiers(raw: &str) -> (String, bool, Option<String>) {
    static GDT_SPAN_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = GDT_SPAN_RE.get_or_init(|| Regex::new(r"\{\\[Ff]gdt;([^}]*)\}").ok());
    let mut diameter = false;
    let mut modifier: Option<String> = None;
    let decoded = if let Some(re) = re {
        re.replace_all(raw, |caps: &regex::Captures| {
            let inner = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let mut out = String::new();
            for ch in inner.chars() {
                match ch {
                    'n' => {
                        diameter = true;
                        out.push('⌀');
                    }
                    'm' => {
                        modifier = Some("MMC".to_string());
                        out.push('Ⓜ');
                    }
                    'l' => {
                        modifier = Some("LMC".to_string());
                        out.push('Ⓛ');
                    }
                    'p' => {
                        modifier = Some("P".to_string());
                        out.push('Ⓟ');
                    }
                    's' => {
                        modifier = Some("RFS".to_string());
                        out.push('Ⓢ');
                    }
                    other => {
                        if let Some((_, sym)) = map_gdt_char_symbol(other) {
                            out.push_str(sym);
                        } else {
                            out.push(other);
                        }
                    }
                }
            }
            out
        })
        .into_owned()
    } else {
        raw.to_string()
    };

    if decoded.contains('⌀')
        || decoded.contains('Ø')
        || decoded.contains('Φ')
        || decoded.contains("%%c")
    {
        diameter = true;
    }
    if modifier.is_none() {
        if decoded.contains('Ⓜ') {
            modifier = Some("MMC".to_string());
        } else if decoded.contains('Ⓛ') {
            modifier = Some("LMC".to_string());
        } else if decoded.contains('Ⓟ') {
            modifier = Some("P".to_string());
        }
    }
    (decoded, diameter, modifier)
}

/// Parse an AutoCAD `TOLERANCE` feature control frame string (`{\Fgdt;j}%%v{\Fgdt;n}0.05{\Fgdt;m}%%vA%%vB%%vC^J...`).
pub fn parse_gdt_tolerance_text(raw: &str) -> Vec<GdtRow> {
    static GDT_CODE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let gdt_re = GDT_CODE_RE.get_or_init(|| Regex::new(r"\{\\[Ff]gdt;([^}]*)\}").ok());

    let mut rows = Vec::new();
    let normalized = raw.replace("^J", "\n").replace("\\P", "\n");
    for line in normalized.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = if line.contains("%%v") || line.contains("%%V") {
            line.split("%%v")
                .flat_map(|p| p.split("%%V"))
                .collect()
        } else if line.contains('|') {
            line.split('|').collect()
        } else {
            vec![line]
        };
        if parts.is_empty() {
            continue;
        }

        let first = parts[0].trim();
        let mut char_hit: Option<(&'static str, &'static str)> = None;
        if let Some(re) = gdt_re {
            if let Some(c) = re.captures(first).and_then(|m| m.get(1)) {
                if let Some(ch) = c.as_str().chars().next() {
                    char_hit = map_gdt_char_symbol(ch);
                }
            }
        }
        if char_hit.is_none() {
            for ch in first.chars() {
                if let Some(hit) = map_gdt_char_symbol(ch) {
                    if !ch.is_ascii_alphabetic() {
                        char_hit = Some(hit);
                        break;
                    }
                }
            }
        }
        // Composite Feature Control Frame: a continuation row starts with an empty characteristic
        // compartment (e.g. `%%v%%c0.05%%vA`) and inherits the geometric characteristic from row 1.
        let (characteristic, symbol) = if let Some(hit) = char_hit {
            (hit.0.to_string(), hit.1.to_string())
        } else if first.is_empty() && !rows.is_empty() {
            let prev: &GdtRow = rows.last().unwrap();
            (prev.characteristic.clone(), prev.symbol.clone())
        } else {
            continue;
        };

        let tol_raw = parts.get(1).copied().unwrap_or("").trim();
        let (tol_decoded, diameter_zone, material_modifier) = decode_gdt_modifiers(tol_raw);
        // Only parse a single numeric tolerance token (with optional leading diameter symbol and
        // trailing material modifier). Compound per-unit tolerances like `0.01/100` MUST return
        // `None` rather than concatenating digits into `0.011` (#5.7).
        let tol_num: Option<f64> = {
            let mut s = tol_decoded.trim();
            loop {
                let t = s.trim_start();
                let next = t
                    .strip_prefix("S⌀")
                    .or_else(|| t.strip_prefix("SØ"))
                    .or_else(|| t.strip_prefix("SΦ"))
                    .or_else(|| t.strip_prefix("%%c"))
                    .or_else(|| t.strip_prefix("%%C"))
                    .or_else(|| t.strip_prefix('⌀'))
                    .or_else(|| t.strip_prefix('Ø'))
                    .or_else(|| t.strip_prefix('ø'))
                    .or_else(|| t.strip_prefix('Φ'))
                    .or_else(|| t.strip_prefix('φ'));
                match next {
                    Some(rest) => s = rest.trim_start(),
                    None => break,
                }
            }
            loop {
                let trimmed = s.trim_end();
                let next = trimmed
                    .strip_suffix('Ⓜ')
                    .or_else(|| trimmed.strip_suffix('Ⓛ'))
                    .or_else(|| trimmed.strip_suffix('Ⓢ'))
                    .or_else(|| trimmed.strip_suffix('Ⓟ'))
                    .or_else(|| trimmed.strip_suffix('Ⓕ'))
                    .or_else(|| trimmed.strip_suffix("(M)"))
                    .or_else(|| trimmed.strip_suffix("(L)"))
                    .or_else(|| trimmed.strip_suffix("(S)"));
                match next {
                    Some(rest) => s = rest.trim_end(),
                    None => break,
                }
            }
            let normalized_num = s.trim().replace(',', ".");
            if !normalized_num.is_empty()
                && normalized_num
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'.' || b == b'+')
                && normalized_num.bytes().filter(|&b| b == b'.').count() <= 1
            {
                normalized_num.parse::<f64>().ok().filter(|v| v.is_finite())
            } else {
                None
            }
        };

        let mut datums = Vec::new();
        for &d_part in parts.iter().skip(2) {
            let (d_dec, _, _) = decode_gdt_modifiers(d_part.trim());
            let clean = d_dec.trim();
            if !clean.is_empty() {
                datums.push(clean.to_string());
            }
        }

        rows.push(GdtRow {
            characteristic,
            symbol,
            diameter_zone,
            tolerance_value: tol_num,
            raw_tolerance: tol_decoded.trim().to_string(),
            material_modifier,
            datums,
        });
    }
    rows
}


/// Compare physical anchors before rounding coordinates for presentation.
pub(crate) fn anchor_order(
    (ax, ay, ah): (f64, f64, &str),
    (bx, by, bh): (f64, f64, &str),
) -> std::cmp::Ordering {
    by.total_cmp(&ay).then_with(|| ax.total_cmp(&bx)).then_with(|| ah.cmp(bh))
}

pub(crate) fn tolerance_display(ctx: &crate::decode_ctx::DocDecodeCtx, raw: &str) -> String {
    let rows = crate::protocol::parse_gdt_tolerance_text(raw);
    let txt = if !rows.is_empty() {
        rows.iter()
            .map(|r| {
                if r.datums.is_empty() {
                    format!("{} {}", r.symbol, r.raw_tolerance)
                } else {
                    format!("{} {} | {}", r.symbol, r.raw_tolerance, r.datums.join(" | "))
                }
            })
            .collect::<Vec<_>>()
            .join(" / ")
    } else {
        ctx.strip_mtext(
            &raw.replace("%%v", " | ").replace("^J", " / "),
            "",
        )
    };
    txt.trim().to_string()
}
