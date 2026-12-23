import type { Box } from '../../shared/types.ts'

const MARGIN = 0.025
const MIN_PAD = 0.005

/**
 * The part of the drawing covered by the whole SVG picture.
 *
 * `render` reports the box around the shapes, but it draws them inside two
 * margins: `overview_frame` and `Viewport::from_rendered` in render.rs. Without
 * this, every highlight and coordinate would be slightly off.
 */
export function pictureBox([xmin, ymin, xmax, ymax]: Box, width: number, height: number): Box {
  const w = xmax - xmin
  const h = ymax - ymin
  const minPad = Math.max(w, h, 1e-9) * MIN_PAD
  const framedW = Math.max(w + 2 * Math.max(w * MARGIN, minPad), 1e-6)
  const framedH = Math.max(h + 2 * Math.max(h * MARGIN, minPad), 1e-6)
  const usable = 1 - 2 * MARGIN
  const scale = Math.min((width * usable) / framedW, (height * usable) / framedH)
  const x = (xmin + xmax) / 2
  const y = (ymin + ymax) / 2
  const halfW = width / scale / 2
  const halfH = height / scale / 2
  return [x - halfW, y - halfH, x + halfW, y + halfH]
}
