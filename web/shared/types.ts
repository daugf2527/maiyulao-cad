/** Types that both the page and the helper use. Anything used by only one side lives with that side. */

export type Box = [xmin: number, ymin: number, xmax: number, ymax: number]
export type Point = { x: number; y: number }
export type Vec = [x: number, y: number]

/** A note pinned to a place on the drawing, as the CLI's `--notes-json` expects it. */
export type NoteText = Point & { message: string }

/** Far more than a person writes on one drawing. */
export const MAX_NOTES = 1000

export const EXPORT_KINDS = ['drawing', 'dxf', 'pdf', 'pdf-all', 'svg', 'png', 'csv-blocks', 'csv-layers', 'notes-dwg', 'notes-dxf'] as const
export type ExportKind = (typeof EXPORT_KINDS)[number]

export type Drawing = {
  canOrder?: boolean
  layout: string
  width: number
  height: number
  /** The world area the whole picture covers, including its margins. */
  bbox: Box
  elements: number
  /** It looks empty, but there are objects that cannot be shown. */
  unseen?: true
  svg: string
  /** Optional `DrawBinaryV1` (`CDRW`) payload replacing XML SVG for worker rendering. */
  binary?: ArrayBuffer
}

/** One visible piece of an object, in world units. A line has one piece, a block has many. */
export type Part = {
  etype: string
  layer: string
  bbox: Box
  points: Vec[]
  /** Packed world `[x0, y0, x1, y1, ...]` coordinates avoiding `Vec[]` allocations on large binary selections. */
  flatPoints?: Float64Array
  closed: boolean
}

/** Something that is selected and edited as a whole, as in AutoCAD: a line, a text, or a complete block. */
export type Entity = {
  handle_hex: string
  /** Viewport/space qualifier in multi-viewport PaperSpace so copies across viewports remain distinct. */
  space?: string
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
  /** `justify` is left out for text that starts at its point. */
  | { type: 'text'; at: Vec; value: string; height: number; rotation_deg: number; justify?: Justify }
  /** `major_axis` goes from the centre to the far end, and `ratio` is the short half as a share of it. */
  | { type: 'ellipse'; center: Vec; major_axis: Vec; ratio: number }
  | Dimension
  /** Each hole has its own points and bends, like the outline. A solid fill has no scale and no angle. */
  | { type: 'hatch'; points: Vec[]; bulges: number[]; holes: Vec[][]; hole_bulges: number[][]; pattern: HatchPattern; pattern_scale?: number; pattern_angle?: number }
  /** An arrow at the first point. `style` is a dimension style, which has the size of the arrow. */
  | { type: 'leader'; points: Vec[]; style: string }
  /** Several lines, from the top left corner of its box. A width of 0 never breaks a line. */
  | { type: 'mtext'; at: Vec; value: string; height: number; width: number }

/** Where a text sits around its point: top, middle, bottom or the line it stands on, and left, centre or right. */
export const JUSTIFIES = ['L', 'C', 'R', 'TL', 'TC', 'TR', 'ML', 'MC', 'MR', 'BL', 'BC', 'BR'] as const
export type Justify = (typeof JUSTIFIES)[number]

/** The patterns that the CLI can draw (`raw_pat_def` in hatch_patterns.rs), without its second names for the same one. */
export const HATCH_PATTERNS = [
  'SOLID', 'ANSI31', 'ANSI32', 'ANSI33', 'ANSI34', 'ANSI35', 'ANSI36', 'ANSI37', 'ANSI38', 'AR-CONC', 'AR-SAND', 'AR-BRSTD', 'AR-HBONE',
  'GRAVEL', 'EARTH', 'CLAY', 'PLAST', 'DASH', 'DOTS',
] as const
export type HatchPattern = (typeof HATCH_PATTERNS)[number]

/**
 * A size on the drawing, from `from` to `to`. On a circle these are the centre and a point of it, and for an angle
 * they are a point on each side. `offset` is how far the line of a radius goes on, or the size of the arc of an angle.
 */
export type Dimension = { type: 'dimension'; from: Vec; to: Vec; text_middle_point: Vec; style: string } & (
  | { mode: 'linear'; axis: 'x' | 'y'; dim_line_point: Vec }
  | { mode: 'aligned'; dim_line_point: Vec }
  | { mode: 'radius' | 'diameter'; offset: number }
  | { mode: 'angular'; vertex: Vec; offset: number }
)
/** `height` is that of the text in drawing units, with the scale of the style in it. `comma` writes 1,5 for 1.5. */
/** `isLevel` text never turns with its line (DIMTIH). */
export type DimStyle = { name: string; height: number; decimals: number; comma: boolean; isLevel?: true }

/** The line weights that CAD programs know, in hundredths of a millimetre. */
export const LINE_WEIGHTS = [0, 5, 9, 13, 15, 18, 20, 25, 30, 35, 40, 50, 53, 60, 70, 80, 90, 100, 106, 120, 140, 158, 200, 211]
/** How an object looks when it does not follow its layer, with the CLI's own names. */
export type OwnLook = { color?: number; linetype?: string; lineweight?: number }
/** New values for the chosen objects. `value` is the text of a TEXT or MTEXT, and `attributes` are those of a block, by tag. */
export type Settings = OwnLook & { layer?: string; value?: string; attributes?: Record<string, string> }
/**
 * What an object has of its own. What it takes from its layer is left out. The numbers are those of DXF: colour 0 and
 * line weight -2 follow the block, and line weight -3 is the default. A colour outside the palette is `#rrggbb`.
 */
export type Own = { color?: number | string; lineType?: string; weight?: number; text?: string; styled?: true; fields?: BlockText[] }
/** A text that belongs to a block, such as the date in a title block. */
export type BlockText = { tag: string; value: string }
/** `styled` text has fonts or colours inside it, which are lost when it changes. `dimStyle` is the one in use. */
export type Properties = { showWeights: boolean; /** Patterns get the lines of the inch library. The unit of the drawing says nothing about it. */ inchPatterns?: boolean; lineTypes: string[]; dimStyles: DimStyle[]; dimStyle: string; own: Record<string, Own> }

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
  /** Many lines at once. One object can be cut in more than one place. */
  | { op: 'cuts'; cuts: Cut[] }
export type ExtendAction = { op: 'extend'; to: string; end: 'start' | 'end' }
export type Cut = { handle_hex: string } & (
  | ExtendAction
  /** Takes away the part between two points. */
  | { op: 'break'; at: Vec; to: Vec }
  /** Takes away one end: the side of `pick`, up to a short line that goes across. */
  | { op: 'trim'; across: [Vec, Vec]; pick: Vec }
  | { op: 'delete' }
)
/** Changes to one object, or to a few that need each other. */
export type CurveAction =
  | { op: 'offset'; distance: number; side: 'left' | 'right' | 'inside' | 'outside' }
  | ExtendAction
  | { op: 'break'; at: Vec; to?: Vec }
  | { op: 'draw_order'; to: 'front' | 'back' }
  | { op: 'draw_order'; below: string[] }
  | { op: 'join'; tolerance: number }
  | { op: 'fillet'; radius: number; picks: [Vec, Vec] }
  | { op: 'chamfer'; distance: number; distance2: number; picks: [Vec, Vec] }
/** What happens to the chosen objects. */
export type ChangeAction = EachAction | CurveAction
export type AddAction = { op: 'add'; layer: string; shapes: Shape[] } & OwnLook
export type EditAction = ChangeAction | AddAction
/** `targets` is empty when something is added. */
export type EditRequest = { action: EditAction; targets: EditTarget[] }
/** The CLI's own limit for one text (`check_text` in properties.rs). */
export const MAX_TEXT = 255
/** The same for a text with several lines (`encode_mtext_content` in entities.rs). */
export const MAX_LONG_TEXT = 16_384
/** The CLI's own limits for one fill (`hatch` in curves.rs): the points of its outline and holes together, and its holes. */
export const MAX_FILL_POINTS = 4096
export const MAX_FILL_HOLES = 256
/** The CLI's own limit for one leader (`Leader` in entities.rs). */
export const MAX_LEADER_POINTS = 4096
/** Far more than a person clicks for one polyline. */
export const MAX_POINTS = 10_000
/** The CLI's own limit for one edit (`EditRequest` in transaction.rs). */
export const MAX_TARGETS = 1024

/** The most copies that one array may have. The CLI allows more, but then neither side stays quick. */
export const MAX_CELLS = 10_000

/** `color` is AutoCAD's colour number. A hidden layer is off or frozen in the file. */
export type LayerInfo = { name: string; color: number; hidden: boolean }

/** `bytes` is the size of this version, so the page knows how much undo history costs. */
export type Doc = { id: string; name: string; bytes: number; /** It was started here, so there is no file that it came from. */ isNew?: boolean }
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
