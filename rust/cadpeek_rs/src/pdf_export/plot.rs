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

/// A --plot page: its viewport, and whether the plotted paper is the layout's whole sheet.
pub(super) struct PlotPage {
    pub vp: PdfViewport,
    /// Only a layout plot (the default `plot_type` 5 branch) puts the layout's own paper on the
    /// page. A window (4), limits (2) or extents (1) plot shows a region or the drawing's
    /// extents, which must not pass for the original sheet frame (#1866 review).
    pub whole_sheet: bool,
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
    ) -> Result<PlotPage, String> {
        let l = doc
            .objects
            .values()
            .find_map(|o| match o {
                ObjectType::Layout(l) if l.block_record == prepared.block_record_handle => Some(l),
                _ => None,
            })
            .ok_or("InvalidArgs: missing paper layout")?;
        if l.name.eq_ignore_ascii_case("model") {
            return Err(format!("InvalidArgs: {} requires a named paper layout", l.name));
        }
        let paper_unit_mm = match l.plot_paper_units {
            0 => 25.4,
            1 => 1.0,
            other => {
                return Err(format!(
                    "InvalidArgs: {} uses unsupported plot paper units ({other})",
                    l.name
                ));
            }
        };
        let margins = [
            l.plot_margin_left,
            l.plot_margin_right,
            l.plot_margin_top,
            l.plot_margin_bottom,
        ];
        if l.plot_scale_numerator <= 0.0
            || l.plot_scale_denominator <= 0.0
            || !l.plot_scale_numerator.is_finite()
            || !l.plot_scale_denominator.is_finite()
            || ![l.paper_width, l.paper_height]
                .iter()
                .all(|n| n.is_finite() && (10.0..=5000.0).contains(n))
            || margins.iter().any(|n| !n.is_finite() || *n < 0.0)
            || (l.paper_width - l.plot_margin_left - l.plot_margin_right) <= 1.0
            || (l.paper_height - l.plot_margin_bottom - l.plot_margin_top) <= 1.0
            || !l.plot_origin_x.is_finite()
            || !l.plot_origin_y.is_finite()
            || !(0..=3).contains(&l.plot_rotation)
        {
            return Err(format!(
                "InvalidArgs: {} has invalid paper size, margins, scale, or rotation",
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

        let mm_per_unit = paper_unit_mm * (l.plot_scale_numerator / l.plot_scale_denominator);
        let scale = PT * mm_per_unit;
        let (ml, mr, mt, mb) = (
            l.plot_margin_left,
            l.plot_margin_right,
            l.plot_margin_top,
            l.plot_margin_bottom,
        );
        let print_w_mm = l.paper_width - ml - mr;
        let print_h_mm = l.paper_height - mb - mt;

        // `whole_sheet` is true only on the layout branch. An invalid window or limits falls back
        // to it and so does plot the layout paper; extents stay false even without a smart bbox,
        // so a witness never trusts a frame it cannot tell apart from a crop (fail closed).
        let (src, whole_sheet) = match l.plot_type {
            4 if l.plot_window_max_x > l.plot_window_min_x
                && l.plot_window_max_y > l.plot_window_min_y =>
            {
                (
                    [
                        l.plot_window_min_x,
                        l.plot_window_min_y,
                        l.plot_window_max_x,
                        l.plot_window_max_y,
                    ],
                    false,
                )
            }
            2 if l.max_limits.0 > l.min_limits.0 && l.max_limits.1 > l.min_limits.1 => (
                [
                    l.min_limits.0,
                    l.min_limits.1,
                    l.max_limits.0,
                    l.max_limits.1,
                ],
                false,
            ),
            1 => {
                if let Some(sb) = prepared.smart_bbox {
                    ([sb.0, sb.1, sb.2, sb.3], false)
                } else {
                    ([0.0, 0.0, print_w_mm / mm_per_unit, print_h_mm / mm_per_unit], false)
                }
            }
            _ => ([0.0, 0.0, print_w_mm / mm_per_unit, print_h_mm / mm_per_unit], true),
        };

        let (do_rot, cos_a, sin_a, out_w_mm, out_h_mm) = match l.plot_rotation {
            1 => (true, 0.0, 1.0, l.paper_height, l.paper_width),
            2 => (true, -1.0, 0.0, l.paper_width, l.paper_height),
            3 => (true, 0.0, -1.0, l.paper_height, l.paper_width),
            _ => (false, 1.0, 0.0, l.paper_width, l.paper_height),
        };
        let rot = |x: f64, y: f64| (x * cos_a - y * sin_a, x * sin_a + y * cos_a);
        let (rx0, ry0) = rot(src[0], src[1]);
        let (rx1, ry1) = rot(src[2], src[3]);
        let (rmin_x, rmin_y, rmax_x, rmax_y) = (rx0.min(rx1), ry0.min(ry1), rx0.max(rx1), ry0.max(ry1));
        let (out_ml, out_mb, out_pw, out_ph) = match l.plot_rotation {
            1 => (mt, ml, print_h_mm, print_w_mm),
            2 => (mr, mt, print_w_mm, print_h_mm),
            3 => (mb, mr, print_h_mm, print_w_mm),
            _ => (ml, mb, print_w_mm, print_h_mm),
        };
        let (xmin, ymin) = if l.plot_flags.plot_centered {
            let off_x_mm = out_ml + 0.5 * (out_pw - (rmax_x - rmin_x) * mm_per_unit);
            let off_y_mm = out_mb + 0.5 * (out_ph - (rmax_y - rmin_y) * mm_per_unit);
            (rmin_x - off_x_mm / mm_per_unit, rmin_y - off_y_mm / mm_per_unit)
        } else {
            let (ox, oy) = (l.plot_origin_x, l.plot_origin_y);
            let (off_x_mm, off_y_mm) = (out_ml + ox, out_mb + oy);
            (rmin_x - off_x_mm / mm_per_unit, rmin_y - off_y_mm / mm_per_unit)
        };
        let vp = PdfViewport {
            xmin,
            ymin,
            scale,
            pad: 0.0,
            width_pt: (out_w_mm * PT) as f32,
            height_pt: (out_h_mm * PT) as f32,
            do_rot,
            cos_a,
            sin_a,
            lineweights: l.plot_flags.print_lineweights,
            to_scale: true,
        };
        Ok(PlotPage { vp, whole_sheet })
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
