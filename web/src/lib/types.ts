import type { Box, NoteText, Vec } from '../../shared/types.ts'

export type Theme = 'light' | 'dark'
export type Doc = { id: string; name: string }
export type Note = NoteText & { id: string }

export type Units = { name: string; to_meters: number | null }

export type Inspect = {
  inspect: {
    active_layout: string
    layouts: { name: string }[]
    other_layouts?: { name: string }[]
    visible_entities: number
    probe: { version_code: string; file_size_bytes: number }
    title_block: Record<string, unknown> | null
    design_notes: { header?: string; text: string }[]
    native_tables: { table_title?: string; grid: (string | null)[][] }[]
    missing_shx_fonts?: string[]
    xrefs?: unknown[]
    needs_oda_fallback: boolean
    oda_fallback_reason: string | null
  }
}

export type LayerGroup = { layer: string; count: number }
export type Layers = { groups: LayerGroup[] }

export type Measure = {
  units: Units
  total_linear_length: number
  total_net_area: number
  loops_incomplete: boolean
  degraded: boolean
  scale_source: string
  by_block: { block: string; count: number }[]
  by_layer: { layer: string; total_length: number; closed_area: number }[]
}

export type Room = {
  id: number
  name: string | null
  area_m2: number | null
  area_cad: number
  bbox: Box
  vertices: Vec[]
}
export type Rooms = { rooms: Room[]; rooms_total_area_m2: number | null }

export type Instances = { total: number; instances: { block_name: string; canonical_block: string; bbox: Box | null }[] }

export type DimIssue = {
  handle: string
  x: number
  y: number
  shown: string
  measured_cad: number
  parsed_shown?: number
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

export type Entity = {
  handle_hex: string
  etype: string
  layer: string
  bbox: Box
  text: string | null
  length: number
  area: number
  closed: boolean
  /** The outline in world units. Only sent when picking objects on the drawing. */
  points?: Vec[]
}
export type Search = { total: number; hits: Entity[] }
export type AtPoint = { units: Units; entities: Entity[]; returned: number; truncated: boolean }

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

export type Tool = 'select' | 'pan' | 'measure' | 'note'
export type Tab = 'takeoff' | 'check' | 'compare' | 'info'
export type Side = 'before' | 'after'
