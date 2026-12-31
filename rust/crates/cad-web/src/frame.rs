//! Drawing picture framing geometry aligned with `render.rs` (`overview_frame` and
//! `Viewport::from_rendered`), matching `web/server/drawing/frame.ts`.

const MARGIN: f64 = 0.025;
const MIN_PAD: f64 = 0.005;

/// Compute the world-space bounding box covered by the full rendered SVG picture
/// (`[xmin, ymin, xmax, ymax]`), accounting for both outer framing margins applied by `render.rs`.
pub fn picture_box(bbox: [f64; 4], width: u32, height: u32) -> [f64; 4] {
    let [xmin, ymin, xmax, ymax] = bbox;
    let w = (xmax - xmin).abs();
    let h = (ymax - ymin).abs();
    let min_pad = w.max(h).max(1e-9) * MIN_PAD;
    let framed_w = (w + 2.0 * (w * MARGIN).max(min_pad)).max(1e-6);
    let framed_h = (h + 2.0 * (h * MARGIN).max(min_pad)).max(1e-6);
    let usable = 1.0 - 2.0 * MARGIN;
    let wf = f64::from(width.max(1));
    let hf = f64::from(height.max(1));
    let scale = ((wf * usable) / framed_w).min((hf * usable) / framed_h);
    let cx = (xmin + xmax) * 0.5;
    let cy = (ymin + ymax) * 0.5;
    let half_w = wf / scale / 2.0;
    let half_h = hf / scale / 2.0;
    [cx - half_w, cy - half_h, cx + half_w, cy + half_h]
}

#[cfg(test)]
mod tests {
    use super::picture_box;

    #[test]
    fn matches_measured_cli_svg_pictures() {
        let cases = [
            ([0.0, 0.0, 110.86, 90.71], 1200, 982, 9.793, 57.15),
            ([121.84, 162.36, 148.13, 178.83], 1200, 752, 41.29, 57.29),
            ([0.0, -566.17, 1852.19, 63.13], 1200, 408, 0.58618, 57.14),
        ];
        for (bbox, width, height, expected_scale, expected_left) in cases {
            let frame = picture_box(bbox, width, height);
            let px_per_unit = f64::from(width) / (frame[2] - frame[0]);
            assert!((px_per_unit / expected_scale - 1.0).abs() < 0.001);
            assert!(((bbox[0] - frame[0]) * px_per_unit - expected_left).abs() < 0.7);
            let py_per_unit = f64::from(height) / (frame[3] - frame[1]);
            assert!((py_per_unit / px_per_unit - 1.0).abs() < 1e-9);
        }
    }

    #[test]
    fn flat_drawing_still_produces_usable_finite_box() {
        let frame = picture_box([0.0, 5.0, 100.0, 5.0], 1200, 8);
        assert!(frame.iter().all(|v| v.is_finite()));
        assert!(frame[3] > frame[1]);
    }
}
