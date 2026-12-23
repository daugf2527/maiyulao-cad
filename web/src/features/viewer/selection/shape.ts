import type { Box, Entity, Vec } from '../../../../shared/types.ts'
import { worldToSheet, type Sheet } from '../canvas/view.ts'
import { outline } from './hitTest.ts'

/** SVG paths for the selected objects, in sheet coordinates. Zooming and moving then only change a transform. */
export type Shape = { lines: string; areas: string }

/** A bigger selection shows boxes for the rest, so it stays quick to draw. */
const MAX_POINTS = 200_000
/** Fine enough for the closest zoom, which is 400 times. */
const DIGITS = 4

export function shapeOf(entities: Entity[], sheet: Sheet, hidden: ReadonlySet<string>): Shape {
  const lines: string[] = []
  const areas: string[] = []
  let points = 0
  const at = ([x, y]: Vec) => {
    const p = worldToSheet(sheet, { x, y })
    return `${+p.x.toFixed(DIGITS)} ${+p.y.toFixed(DIGITS)}`
  }
  const box = ([xmin, ymin, xmax, ymax]: Box) => `M${at([xmin, ymin])}L${at([xmax, ymin])}L${at([xmax, ymax])}L${at([xmin, ymax])}Z`
  for (const entity of entities) {
    if (points > MAX_POINTS) {
      areas.push(box(entity.bbox))
      continue
    }
    for (const part of entity.parts) {
      if (hidden.has(part.layer)) continue
      const line = outline(part)
      points += line?.length ?? 4
      if (line) lines.push(`M${line.map(at).join('L')}`)
      else areas.push(box(part.bbox))
    }
  }
  return { lines: lines.join(''), areas: areas.join('') }
}
