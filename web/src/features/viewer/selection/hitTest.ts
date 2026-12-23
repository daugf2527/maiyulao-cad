import type { Box, Vec } from '../../../../shared/types.ts'
import { overlaps } from '../../../lib/box.ts'
import type { Entity } from '../../../lib/types.ts'

/** Clips the line to the box (Liang-Barsky). Anything left means they touch. */
function segmentTouches([xmin, ymin, xmax, ymax]: Box, [x1, y1]: Vec, [x2, y2]: Vec) {
  const dx = x2 - x1
  const dy = y2 - y1
  let start = 0
  let end = 1
  for (const [step, room] of [[-dx, x1 - xmin], [dx, xmax - x1], [-dy, y1 - ymin], [dy, ymax - y1]] as const) {
    if (step === 0) {
      if (room < 0) return false
    } else if (step < 0) start = Math.max(start, room / step)
    else end = Math.min(end, room / step)
  }
  return start <= end
}

const LINEWORK = new Set(['LINE', 'LWPOLYLINE', 'POLYLINE', 'ARC', 'CIRCLE', 'ELLIPSE', 'SPLINE'])

/** The line to highlight, or null for things such as text and fills that are picked by their whole area. */
export function outline(entity: Pick<Entity, 'etype' | 'points' | 'closed'>): Vec[] | null {
  const { points, closed, etype } = entity
  if (!points || points.length < 2 || !LINEWORK.has(etype)) return null
  return closed || etype === 'CIRCLE' ? [...points, points[0]!] : points
}

export function touches(box: Box, entity: Entity): boolean {
  const line = outline(entity)
  if (!line) return overlaps(box, entity.bbox)
  return line.some((point, i) => i > 0 && segmentTouches(box, line[i - 1]!, point))
}
