//! PaperSpace has already projected Model geometry through the native
//! viewports. Apply the paper transform once; pens are physical millimetres.
use super::PdfViewport;
use crate::ctb::{self, CtbMap, StbMap};
use crate::rich_ir::{PreparedLayout, ResolvedColor, StyleEntry};
use acadrust::{objects::ObjectType, CadDocument};
use std::{collections::BTreeMap, path::Path};

const PT: f64 = 72. / 25.4;
const MAX_PLOT_STYLE_BYTES: u64 = 16 * 1024 * 1024;
type Rgb = (u8, u8, u8);

fn read_plot_style(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let unreadable = |e: std::io::Error| format!("InvalidArgs: unreadable plot style: {e}");
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .map_err(unreadable)?
        .take(MAX_PLOT_STYLE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(unreadable)?;
    if raw.len() as u64 > MAX_PLOT_STYLE_BYTES {
        return Err("InvalidArgs: plot style exceeds 16 MiB".into());
    }
    Ok(raw)
}

#[derive(Default)]
pub(super) struct Plot {
    filename: Option<String>,
    aci: CtbMap,
    layers: StbMap,
}

impl Plot {
    pub fn new(
        doc: &CadDocument,
        path: Option<&str>,
        bindings: Option<&str>,
    ) -> Result<Self, String> {
        let mut plot = Self::default();
        let Some(path) = path.map(Path::new) else {
            if bindings.is_some() {
                return Err("InvalidArgs: stb_layers requires a style file".into());
            }
            return Ok(plot);
        };
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("InvalidArgs: invalid style filename")?;
        let raw = read_plot_style(path)?;
        let table = ctb::parse_ctb_bytes(name, &raw).map_err(|e| format!("InvalidArgs: {e}"))?;
        plot.filename = Some(name.into());
        if table.is_stb {
            let styles = ctb::stb_map_from_table(&table);
            let map: BTreeMap<String, String> = serde_json::from_str(bindings.unwrap_or("{}"))
                .map_err(|e| format!("InvalidArgs: stb_layers: {e}"))?;
            if map.is_empty() {
                return Err("InvalidArgs: supply explicit stb_layers for named styles".into());
            }
            for (layer, style) in map {
                let pen = styles
                    .get(&style.to_lowercase())
                    .ok_or_else(|| format!("InvalidArgs: missing named style {style}"))?;
                if !doc.layers.contains(&layer)
                    || plot
                        .layers
                        .insert(layer.to_lowercase(), pen.clone())
                        .is_some()
                {
                    return Err(format!("InvalidArgs: unknown or repeated layer {layer}"));
                }
            }
        } else {
            plot.aci = ctb::ctb_map_from_table(&table);
            if bindings.is_some() || plot.aci.is_empty() {
                return Err("InvalidArgs: expected a valid CTB with no stb_layers".into());
            }
        }
        Ok(plot)
    }

    pub fn viewport(
        &self,
        doc: &CadDocument,
        prepared: &PreparedLayout,
    ) -> Result<PdfViewport, String> {
        let l = doc
            .objects
            .values()
            .find_map(|o| match o {
                ObjectType::Layout(l) if l.block_record == prepared.block_record_handle => Some(l),
                _ => None,
            })
            .ok_or("InvalidArgs: missing paper layout")?;
        if l.name.eq_ignore_ascii_case("model")
            || l.plot_type != 5
            || l.plot_paper_units != 1
            || l.plot_rotation != 0
            || l.plot_scale_numerator != l.plot_scale_denominator
            || l.plot_scale_numerator <= 0.
            || (l.plot_flags.use_standard_scale && l.plot_scale_type != 16)
            || ![l.paper_width, l.paper_height]
                .iter()
                .all(|n| (10. ..=5000.).contains(n))
            || [
                l.plot_margin_left,
                l.plot_margin_right,
                l.plot_margin_top,
                l.plot_margin_bottom,
            ]
            .iter()
            .any(|n| *n != 0.)
            || l.plot_flags.plot_centered
            || !l.plot_origin_x.is_finite()
            || !l.plot_origin_y.is_finite()
        {
            return Err(format!(
                "InvalidArgs: {} requires an unrotated, full-bleed mm Layout at 1:1",
                l.name
            ));
        }
        if l.plot_flags.plot_plot_styles
            && !l.plot_style_sheet.is_empty()
            && !self
                .filename
                .as_ref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&l.plot_style_sheet))
        {
            return Err(format!(
                "InvalidArgs: explicitly supply {} with --ctb",
                l.plot_style_sheet
            ));
        }
        Ok(PdfViewport {
            xmin: -l.plot_origin_x,
            ymin: -l.plot_origin_y,
            scale: PT,
            pad: 0.,
            width_pt: (l.paper_width * PT) as f32,
            height_pt: (l.paper_height * PT) as f32,
            do_rot: false,
            cos_a: 1.,
            sin_a: 0.,
            lineweights: l.plot_flags.print_lineweights,
            to_scale: true,
        })
    }

    pub fn pen(&self, s: &StyleEntry, weights: bool, bw: bool) -> (Rgb, f32) {
        let pen = self
            .layers
            .get(&s.layer_name.to_lowercase())
            .or_else(|| match s.color {
                ResolvedColor::Aci(i) => self.aci.get(&u16::from(i)),
                _ => None,
            });
        let mut rgb = match s.color {
            ResolvedColor::Aci(7) => (0, 0, 0),
            ResolvedColor::Aci(i) => acadrust::Color::Index(i).rgb().unwrap_or_default(),
            ResolvedColor::Rgb([r, g, b]) | ResolvedColor::FixedRgb([r, g, b]) => (r, g, b),
        };
        let mut mm = s.lineweight_mm_x100.map_or(0.25, |n| f32::from(n) / 100.);
        if let Some(p) = pen {
            mm = p.lineweight_mm.unwrap_or(mm);
            rgb = p.rgb.unwrap_or(rgb);
            if p.grayscale {
                let g = ((299 * u32::from(rgb.0)
                    + 587 * u32::from(rgb.1)
                    + 114 * u32::from(rgb.2)
                    + 500)
                    / 1000) as u8;
                rgb = (g, g, g);
            }
            let screen = |v: u8| 255 - ((255 - u16::from(v)) * u16::from(p.screen) / 100) as u8;
            rgb = (screen(rgb.0), screen(rgb.1), screen(rgb.2));
        }
        if bw {
            rgb = (0, 0, 0)
        }
        (rgb, if weights { mm * PT as f32 } else { 0. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_plot_style_rejects_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge.ctb");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_PLOT_STYLE_BYTES + 1)
            .unwrap();
        assert_eq!(
            read_plot_style(&path).unwrap_err(),
            "InvalidArgs: plot style exceeds 16 MiB"
        );
        std::fs::write(&path, b"ctb").unwrap();
        assert_eq!(read_plot_style(&path).unwrap(), b"ctb");
    }
}
