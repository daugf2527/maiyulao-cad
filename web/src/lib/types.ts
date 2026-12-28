import type { ChatEvent, DraftStep, ProgramId } from '../../shared/chat.ts'
import type { Box, ChangeAction, Edge, EditTarget, Entity, NoteText, Settings, Vec } from '../../shared/types.ts'

export type { Doc, Entity } from '../../shared/types.ts'

export type Theme = 'light' | 'dark'
export type Note = NoteText & { id: string }

export type Units = { name: string; to_meters: number | null }

export type Inspect = {
  inspect: {
    active_layout: string
    layouts: { name: string }[]
    other_layouts?: { name: string }[]
    visible_entities: number
    mega_sheet_entities?: number
    expansion_deferred?: boolean
    expansion_deferred_reason?: 'clamped_array' | 'entity_budget' | 'memory_budget' | 'resource_limit' | null
    probe: { version_code: string; file_size_bytes: number }
    texts?: { height: number }[]
    title_block?: Record<string, unknown> | null
    design_notes?: { header?: string; text: string }[]
    native_tables?: { table_title?: string; grid: (string | null)[][] }[]
    missing_shx_fonts?: string[]
    linetype_counts?: Record<string, number>
    xrefs?: unknown[]
    needs_oda_fallback: boolean
    oda_fallback_reason: string | null
  }
}

export type LayerGroup = { layer: string; count: number }
export type Layers = { groups: LayerGroup[] }

export type Measure = {
  units: Units
  total_visible_entities: number
  total_linear_length: number | null
  total_net_area: number | null
  loops_incomplete: boolean
  degraded: boolean
  scale_source: string
  by_block: { block: string; count: number }[]
  by_layer: { layer: string; total_length: number | null; closed_area: number | null }[]
}

export type RoomPolygon = { points: Vec[]; holes: Vec[][] }
export type Room = {
  id: number
  name: string | null
  area_m2: number | null
  area_cad: number | null
  bbox: Box
  vertices: Vec[]
  holes?: Vec[][]
  net_polygons?: RoomPolygon[]
}
export type Rooms = { rooms: Room[]; rooms_total_area_m2: number | null }

/** Every placed block of a row. `truncated` is never set by the page's own request, which asks for all of them. */
export type Instances = {
  total: number
  truncated?: boolean
  instances: {
    handle_hex: string
    block_name: string
    canonical_block: string
    layer?: string
    bbox: Box | null
    insert_handle_path?: string[]
  }[]
}

export type DimIssue = {
  handle: string
  x: number
  y: number
  shown: string
  measured_cad: number
  parsed_shown?: number | null
  kind: string
}
export type Audit = {
  total_dims: number
  insunits_name?: string
  dim_anomalies: DimIssue[]
  dim_anchor_anomalies: DimIssue[]
  dim_anchor_anomalies_total: number
  dim_chain_anomalies_total: number
  health?: { findings: { code: string; severity: string; count: number; message: string }[] }
}

/** Text found by the search. Inside a block, the path starts with the block's own handle. */
export type SearchHit = Pick<Entity, 'handle_hex' | 'layer' | 'bbox' | 'text'> & { insert_handle_path?: string[] }
export type Search = { total: number; hits: SearchHit[] }
export type Picked = { units: Units; entities: Entity[]; truncated: boolean }

export type ChangeStatus = 'added' | 'removed' | 'modified'
export type Change = {
  status: ChangeStatus
  entity_type: string
  layer: string
  handle: string
  bbox: Box | null
  detail: string
}
export type Diff = {
  added: number
  removed: number
  modified: number
  total_changes: number
  changes: Change[]
}

/** Enter waits until the last object lookup finishes. */
export type PickStatus = 'pending' | 'failed' | 'ready'

export type ChangeTool =
  | 'move' | 'copy' | 'rotate' | 'scale' | 'mirror' | 'offset' | 'trim' | 'extend' | 'break' | 'drawOrder' | 'join' | 'fillet' | 'chamfer' | 'array' | 'erase'
/** These ask questions like a change, but add something new. DIMENSION is all five kinds of size in one. */
export type AddTool =
  | 'ellipse' | 'hatch' | 'mtext' | 'leader' | 'dimension' | 'dimLinear' | 'dimAligned' | 'dimRadius' | 'dimDiameter' | 'dimAngular'
export type ScriptTool = ChangeTool | AddTool
/** The lines that a change takes away and adds, until the CLI's own picture is there. */
export type Sketch = { gone: Edge[]; shown: Edge[] }
/** `targets` is left out when the change is about the selected objects. */
export type Edit = { action: ChangeAction; targets?: EditTarget[]; sketch?: Sketch }
/** Objects that got new values, such as another layer. Their lines stayed as they were. */
export type SetStep = { handles: string[]; settings: Settings }
/** An object that the AI drew in its draft. The CLI refuses some of them. */
export type LiveStep = DraftStep & { isRefused?: true }
/** What happens to the draft of the AI. `over` is the end of the answer, `isStopped` when the person ended it, and `gone` the end of the draft. */
export type DraftNews =
  | { type: 'begin'; chat: string; docId: string; title?: string; program?: ProgramId }
  | { type: 'steps'; chat: string; docId: string; event: Extract<ChatEvent, { type: 'draw' | 'draw-gone' }> }
  | { type: 'over'; isStopped?: true }
  | { type: 'gone' }
export type DrawTool = 'line' | 'polyline' | 'rectangle' | 'circle' | 'arc' | 'text'
/** The running command. `select` means that none is running. */
export type Tool = 'select' | 'pan' | 'zoom' | 'distance' | 'note' | ScriptTool | DrawTool
/**
 * What the pointer does on the drawing. In `zoom` it draws a box around what to see, in `pick` a click takes one line for the running command, in `write` it ends
 * the text that is being typed, and in `wait` it does nothing, because the command only takes something typed.
 */
export type Mode = 'select' | 'pan' | 'zoom' | 'point' | 'pick' | 'wait' | 'note' | 'write'

/** AutoCAD's drawing aids, from the status bar. */
export type Aid = 'grid' | 'gridSnap' | 'ortho' | 'polar' | 'snap' | 'track' | 'lineWeights'

export type ToastMessage = { message: string; bad?: boolean; action?: { label: string; run: () => void } }
/** Shows a short message above the command line. */
export type Notify = (message: string, options?: Omit<ToastMessage, 'message'>) => void
export type Tab = 'takeoff' | 'check' | 'compare' | 'info' | 'ask'
export type Side = 'before' | 'after'
