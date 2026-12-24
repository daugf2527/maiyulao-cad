/** Types that both the page and the helper use. Anything used by only one side lives with that side. */

export type Box = [xmin: number, ymin: number, xmax: number, ymax: number]
export type Point = { x: number; y: number }
export type Vec = [x: number, y: number]

/** A note pinned to a place on the drawing, as the CLI's `--notes-json` expects it. */
export type NoteText = Point & { message: string }

/** Far more than a person writes on one drawing. */
export const MAX_NOTES = 1000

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

/** The line weights that CAD programs know, in hundredths of a millimetre. */
export const LINE_WEIGHTS = [0, 5, 9, 13, 15, 18, 20, 25, 30, 35, 40, 50, 53, 60, 70, 80, 90, 100, 106, 120, 140, 158, 200, 211]
/** New values for the chosen objects, with the CLI's own names. `value` is the text of a TEXT or MTEXT. */
export type Settings = { layer?: string; color?: number; linetype?: string; lineweight?: number; value?: string }
/**
 * What an object has of its own. What it takes from its layer is left out. The numbers are those of DXF: colour 0 and
 * line weight -2 follow the block, and line weight -3 is the default. A colour outside the palette is `#rrggbb`.
 */
export type Own = { color?: number | string; lineType?: string; weight?: number; text?: string; styled?: true }
/** `styled` text has fonts or colours inside it, which are lost when it changes. */
export type Properties = { showWeights: boolean; lineTypes: string[]; own: Record<string, Own> }

/** Changes where every chosen object goes its own way, so one that the CLI refuses can be left out. */
export type EachAction =
  | { op: 'move' | 'copy'; delta: Vec }
  | { op: 'delete' }
  | ({ op: 'set' } & Settings)
  /** With `copy_at`, the originals stay. It is any point of the objects away from `center`. */
  | { op: 'rotate'; center: Vec; angle_deg: number; copy_at?: Vec }
  | { op: 'scale'; center: Vec; factor: number; copy_at?: Vec }
  | { op: 'mirror'; axis: [Vec, Vec]; keep_source: boolean }
  | { op: 'array'; rows: number; cols: number; spacing: Vec }
  /** `items` counts the originals too. `step_deg` is the angle from one to the next. */
  | { op: 'polar'; center: Vec; items: number; step_deg: number }
/** Changes to one object, or to a few that need each other. */
export type CurveAction =
  | { op: 'offset'; distance: number; side: 'left' | 'right' | 'inside' | 'outside' }
  | { op: 'trim'; against: string[]; pick: Vec }
  | { op: 'extend'; to: string; end: 'start' | 'end' }
  | { op: 'break'; at: Vec; to?: Vec }
  | { op: 'join'; tolerance: number }
  | { op: 'fillet'; radius: number; picks: [Vec, Vec] }
  | { op: 'chamfer'; distance: number; distance2: number; picks: [Vec, Vec] }
/** What happens to the chosen objects. */
export type ChangeAction = EachAction | CurveAction
export type AddAction = { op: 'add'; layer: string; shapes: Shape[] }
export type EditAction = ChangeAction | AddAction
/** `targets` is empty when something is added. */
export type EditRequest = { action: EditAction; targets: EditTarget[] }
/** The CLI's own limit for one text (`check_text` in properties.rs). */
export const MAX_TEXT = 255
/** The same for a text with several lines (`encode_mtext_content` in entities.rs). */
export const MAX_LONG_TEXT = 16_384
/** Far more than a person clicks for one polyline. */
export const MAX_POINTS = 10_000
/** The CLI's own limit for one edit (`EditRequest` in transaction.rs). */
export const MAX_TARGETS = 1024

/** The most copies that one array may have. The CLI allows more, but then neither side stays quick. */
export const MAX_CELLS = 10_000

/** `color` is AutoCAD's colour number. A hidden layer is off or frozen in the file. */
export type LayerInfo = { name: string; color: number; hidden: boolean }

/** `bytes` is the size of this version, so the page knows how much undo history costs. */
export type Doc = { id: string; name: string; bytes: number }
/** The new version, and the handles of objects the CLI would not change. */
export type EditResult = { doc: Doc; skipped: string[] }

/** The arc or circle `sweep` radians on from `start`. It is negative for a clockwise arc and a full turn for a circle. */
export type Arc = { center: Vec; radius: number; start: number; sweep: number }
/** One straight or round part of an object. */
export type Edge = { a: Vec; b: Vec } | Arc

/** The exact lines of a sheet. `layer` and `owner` are places in `layers` and `objects`, which keeps big drawings small. */
export type SnapGeometry = {
  layers: string[]
  /** The objects that can be selected. A block owns every line inside it. */
  objects: { handle_hex: string; etype: string; closed: boolean }[]
  /** The edges of one object are together, and in order. */
  edges: (Edge & { layer: number; owner: number })[]
  /** The two ends of curves that are neither straight nor round. */
  ends: { at: Vec; layer: number; owner: number }[]
}
