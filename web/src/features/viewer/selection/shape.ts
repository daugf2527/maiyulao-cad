import type { Box, Entity, Vec } from '../../../../shared/types.ts'
import { worldToSheet, type Sheet } from '../canvas/view.ts'
import { isLineworkType, outline } from './hitTest.ts'

/** SVG paths for the selected objects, in sheet coordinates. Zooming and moving then only change a transform. */
export type Shape = { lines: string; areas: string }

/** A bigger selection shows boxes for the rest, so it stays quick to draw. */
const MAX_POINTS = 200_000
const MAX_COPIES = 1000
/** Enough objects for one path. Adding to a big selection then only draws the last path again. */
const CHUNK = 2000
/** Fine enough for the closest zoom, which is 400 times. */
const DIGITS = 4

/** Objects that are drawn together. `boxes` is for those after the limit. */
export type Chunk = { entities: Entity[]; boxes: boolean }

const partPointCount = (part: Entity['parts'][number]) =>
  part.flatPoints ? part.flatPoints.length >> 1 : part.points.length

export function chunksOf(entities: Entity[]): Chunk[] {
  const chunks: Chunk[] = []
  let points = 0
  for (let i = 0; i < entities.length; i += CHUNK) {
    const chunk = entities.slice(i, i + CHUNK)
    chunks.push({ entities: chunk, boxes: points > MAX_POINTS })
    for (const { parts } of chunk) for (const part of parts) points += partPointCount(part)
  }
  return chunks
}

/** How many copies are drawn with all their lines, and how many more as boxes, so an array stays quick to draw. */
export function copiesFor(entities: Entity[]): { full: number; boxes: number } {
  const points = entities.reduce((sum, { parts }) => parts.reduce((all, part) => all + partPointCount(part), sum), 0)
  return { full: Math.min(MAX_COPIES, Math.max(1, Math.floor(MAX_POINTS / Math.max(1, points)))), boxes: MAX_COPIES }
}

export const sameChunk = (a: Chunk, b: Chunk) =>
  a.boxes === b.boxes && a.entities.length === b.entities.length && a.entities.every((entity, i) => entity === b.entities[i])

export function shapeOf({ entities, boxes }: Chunk, sheet: Sheet, hidden: ReadonlySet<string>): Shape {
  const lines: string[] = []
  const areas: string[] = []
  const at = ([x, y]: Vec) => {
    const p = worldToSheet(sheet, { x, y })
    return `${+p.x.toFixed(DIGITS)} ${+p.y.toFixed(DIGITS)}`
  }
  const box = ([xmin, ymin, xmax, ymax]: Box) => `M${at([xmin, ymin])}L${at([xmax, ymin])}L${at([xmax, ymax])}L${at([xmin, ymax])}Z`
  for (const entity of entities) {
    if (boxes) {
      areas.push(box(entity.bbox))
      continue
    }
    for (const part of entity.parts) {
      if (hidden.has(part.layer)) continue
      const fp = part.flatPoints
      if (fp && fp.length >= 4 && isLineworkType(part.etype)) {
        const segs: string[] = []
        for (let i = 0; i < fp.length; i += 2) segs.push(at([fp[i]!, fp[i + 1]!]))
        if (part.closed || part.etype === 'CIRCLE') segs.push(at([fp[0]!, fp[1]!]))
        lines.push(`M${segs.join('L')}`)
        continue
      }
      const line = outline(part)
      if (line) lines.push(`M${line.map(at).join('L')}`)
      else areas.push(box(part.bbox))
    }
  }
  return { lines: lines.join(''), areas: areas.join('') }
}
