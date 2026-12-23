/** Types that both the page and the helper use. Anything used by only one side lives with that side. */

export type Box = [xmin: number, ymin: number, xmax: number, ymax: number]
export type Point = { x: number; y: number }
export type Vec = [x: number, y: number]

/** A note pinned to a place on the drawing, as the CLI's `--notes-json` expects it. */
export type NoteText = Point & { message: string }

export const EXPORT_KINDS = ['pdf', 'pdf-all', 'svg', 'png', 'csv-blocks', 'csv-layers', 'notes-dwg', 'notes-dxf'] as const
export type ExportKind = (typeof EXPORT_KINDS)[number]

export type Drawing = {
  layout: string
  width: number
  height: number
  /** The world area the whole picture covers, including its margins. */
  bbox: Box
  elements: number
  svg: string
}

/** What object snap can lock on to. `layer` is an index into `layers`, which keeps big drawings small. */
export type SnapGeometry = {
  layers: string[]
  lines: { a: Vec; b: Vec; layer: number }[]
  /** Angles are in radians. `sweep` is negative for a clockwise arc and a full turn for a circle. */
  arcs: { center: Vec; radius: number; start: number; sweep: number; layer: number }[]
  /** The two ends of curves that are neither straight nor round. */
  ends: { at: Vec; layer: number }[]
}
