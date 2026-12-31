import type { Edge, Point, Vec } from '../../../../shared/types.ts'
import type { Curve } from '../../../lib/curves.ts'
import { angleTo, isArc, meetings, ROUNDING, toPoint, toVec } from '../../../lib/edges.ts'
import { distance, turnOf } from '../../../lib/points.ts'
import { problem, type Outcome } from './ending.ts'

/** A round corner, or a straight cut with its distance on each line. */
export type Corner = { radius: number } | { distances: [number, number] }
/** A line, and the place where it was clicked. That side of it stays. */
export type Side = { curve: Curve; at: Point }

const along = (from: Point, [dx, dy]: Vec, length: number): Point => ({ x: from.x + dx * length, y: from.y + dy * length })
const measure = (from: Point, [dx, dy]: Vec, to: Point) => (to.x - from.x) * dx + (to.y - from.y) * dy

/** Joins two lines in a corner. The same rules as `corner` in construction.rs. */
export function corner(first: Side, second: Side, shape: Corner): Outcome {
  const lines = [first, second].map(({ curve, at }) => ({ edge: curve.edges[0]!, at }))
  if ([first, second].some(({ curve }) => curve.etype !== 'LINE') || lines.some(({ edge }) => isArc(edge))) return problem('EDIT_LINES_ONLY')
  const [meeting] = meetings(lines[0]!.edge, lines[1]!.edge)
  if (first.curve === second.curve || !meeting) return problem('EDIT_NO_CORNER')

  const sharp = 'radius' in shape ? shape.radius === 0 : shape.distances.every((size) => size === 0)
  if (!sharp && first.curve.layer !== second.curve.layer) return problem('EDIT_LAYERS')

  /** From the corner along each line, toward the side that stays. */
  const sides = lines.map(({ edge, at }) => {
    const { a, b } = edge as { a: Vec; b: Vec }
    const length = Math.hypot(b[0] - a[0], b[1] - a[1])
    const way: Vec = [(b[0] - a[0]) / length, (b[1] - a[1]) / length]
    const forward = measure(meeting, way, at) > 0
    return { way: forward ? way : ([-way[0], -way[1]] as Vec), near: toPoint(forward ? a : b), far: toPoint(forward ? b : a), length }
  })
  const [u, v] = [sides[0]!.way, sides[1]!.way]
  /** Half the angle between the two lines. */
  const half = Math.acos(Math.min(1, Math.max(-1, u[0] * v[0] + u[1] * v[1]))) / 2
  const cuts = 'radius' in shape ? Array.from({ length: 2 }, () => shape.radius / Math.tan(half)) : shape.distances
  const ends = sides.map(({ way }, i) => along(meeting, way, sharp ? 0 : cuts[i]!))
  if (sides.some(({ way, far, length }, i) => measure(ends[i]!, way, far) <= ROUNDING * length)) return problem('EDIT_CORNER_BIG')

  const gone: Edge[] = []
  const shown: Edge[] = []
  sides.forEach(({ way, near }, i) => {
    const change = { a: toVec(near), b: toVec(ends[i]!) }
    if (distance(near, ends[i]!) > 0) (measure(ends[i]!, way, near) < 0 ? gone : shown).push(change)
  })
  if (!sharp && 'radius' in shape) {
    const middle = Math.hypot(u[0] + v[0], u[1] + v[1])
    const center = along(meeting, [(u[0] + v[0]) / middle, (u[1] + v[1]) / middle], shape.radius / Math.sin(half))
    const round = { center: toVec(center), radius: shape.radius, start: 0, sweep: 0 }
    const start = angleTo(round, ends[0]!)
    shown.push({ ...round, start, sweep: turnOf(angleTo(round, ends[1]!) - start) })
  } else if (!sharp) shown.push({ a: toVec(ends[0]!), b: toVec(ends[1]!) })

  const picks: [Vec, Vec] = [toVec(first.at), toVec(second.at)]
  const action = 'radius' in shape || sharp
    ? ({ op: 'fillet', radius: 'radius' in shape ? shape.radius : 0, picks } as const)
    : ({ op: 'chamfer', distance: shape.distances[0], distance2: shape.distances[1], picks } as const)
  return { edit: { action, targets: [first.curve, second.curve], sketch: { gone, shown } } }
}
