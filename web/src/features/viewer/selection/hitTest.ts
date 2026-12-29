import { contains, overlaps } from '../../../../shared/box.ts'
import type { Box, Entity, Part, Vec } from '../../../../shared/types.ts'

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

/** The line of one piece, or null for things such as text and fills that are picked by their whole area. */
export function outline({ points, closed, etype }: Omit<Part, 'layer' | 'bbox'>): Vec[] | null {
  if (points.length < 2 || !LINEWORK.has(etype)) return null
  return closed || etype === 'CIRCLE' ? [...points, points[0]!] : points
}

function partTouches(box: Box, part: Part): boolean {
  if (!overlaps(box, part.bbox)) return false
  const line = outline(part)
  return !line || line.some((point, i) => i > 0 && segmentTouches(box, line[i - 1]!, point))
}

type Hidden = ReadonlySet<string>

/** True when a visible piece of the object is in the box, even a little. */
export const touches = (box: Box, entity: Entity, hidden: Hidden) =>
  overlaps(box, entity.bbox) && entity.parts.some((part) => !hidden.has(part.layer) && partTouches(box, part))

/** True when everything you can see of the object is in the box. */
export function isInside(box: Box, entity: Entity, hidden: Hidden) {
  if (!overlaps(box, entity.bbox)) return false
  let seen = false
  for (let i = 0; i < entity.parts.length; i += 1) {
    const part = entity.parts[i]!
    if (hidden.has(part.layer)) continue
    if (!contains(box, part.bbox)) return false
    seen = true
  }
  return seen
}
