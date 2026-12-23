/** Types that both the page and the helper use. Anything used by only one side lives with that side. */

export type Box = [xmin: number, ymin: number, xmax: number, ymax: number]
export type Point = { x: number; y: number }
export type Vec = [x: number, y: number]

/** A note pinned to a place on the drawing, as the CLI's `--notes-json` expects it. */
export type NoteText = Point & { message: string }

export const EXPORT_KINDS = ['drawing', 'pdf', 'pdf-all', 'svg', 'png', 'csv-blocks', 'csv-layers', 'notes-dwg', 'notes-dxf'] as const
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

/** One visible piece of an object, in world units. A line has one piece, a block has many. */
export type Part = { etype: string; layer: string; bbox: Box; points: Vec[]; closed: boolean }

/** Something that is selected and edited as a whole, as in AutoCAD: a line, a text, or a complete block. */
export type Entity = {
  handle_hex: string
  etype: string
  layer: string
  bbox: Box
  text: string | null
  length: number
  area: number
  /** The block's name inside the file. Only blocks have one. */
  block?: string
  parts: Part[]
}

export type EditTarget = Pick<Entity, 'handle_hex' | 'etype' | 'block'>
/** A new object, as the CLI's `--edit` takes it. Angles are in degrees and run against the clock. */
export type Shape =
  | { type: 'line'; from: Vec; to: Vec }
  /** One bulge for each point: how far the part after it bends. 0 is straight, and the last one is 0 unless closed. */
  | { type: 'polyline'; points: Vec[]; bulges: number[]; closed: boolean }
  | { type: 'circle'; center: Vec; radius: number }
  | { type: 'arc'; center: Vec; radius: number; start_deg: number; end_deg: number }
  | { type: 'text'; at: Vec; value: string; height: number; rotation_deg: number }

/** What happens to the chosen objects. */
export type ChangeAction = { op: 'move' | 'copy'; delta: Vec } | { op: 'delete' }
export type AddAction = { op: 'add'; layer: string; shapes: Shape[] }
export type EditAction = ChangeAction | AddAction
/** `targets` is empty when something is added. */
export type EditRequest = { action: EditAction; targets: EditTarget[] }
/** The CLI's own limit for one text (`check_text` in properties.rs). */
export const MAX_TEXT = 255
/** The CLI's own limit for one edit (`EditRequest` in transaction.rs). */
export const MAX_TARGETS = 1024

/** `color` is AutoCAD's colour number. A hidden layer is off or frozen in the file. */
export type LayerInfo = { name: string; color: number; hidden: boolean }

/** `bytes` is the size of this version, so the page knows how much undo history costs. */
export type Doc = { id: string; name: string; bytes: number }
/** The new version, and the handles of objects the CLI would not change. */
export type EditResult = { doc: Doc; skipped: string[] }

/** What object snap can lock on to. `layer` is an index into `layers`, which keeps big drawings small. */
export type SnapGeometry = {
  layers: string[]
  lines: { a: Vec; b: Vec; layer: number }[]
  /** Angles are in radians. `sweep` is negative for a clockwise arc and a full turn for a circle. */
  arcs: { center: Vec; radius: number; start: number; sweep: number; layer: number }[]
  /** The two ends of curves that are neither straight nor round. */
  ends: { at: Vec; layer: number }[]
}
