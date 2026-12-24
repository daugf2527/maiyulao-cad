import type { Arc, Box, Edge, Point, Vec } from '../../shared/types.ts'
import { boxAround } from '../../shared/box.ts'
import { distance } from './points.ts'

type Line = Exclude<Edge, Arc>

const TURN = 2 * Math.PI
/** Allowance for rounding only. It is a share of a line's length or an angle in radians, never drawing units. */
export const ROUNDING = 1e-9

export const toPoint = ([x, y]: Vec): Point => ({ x, y })
export const toVec = ({ x, y }: Point): Vec => [x, y]
export const isArc = <T extends Edge>(edge: T): edge is T & Arc => 'sweep' in edge
export const isCircle = (edge: Edge) => isArc(edge) && Math.abs(edge.sweep) >= TURN - ROUNDING

export const onArc = ({ center, radius }: Arc, angle: number): Point => ({
  x: center[0] + radius * Math.cos(angle),
  y: center[1] + radius * Math.sin(angle),
})
export const angleTo = ({ center }: Arc, p: Point) => Math.atan2(p.y - center[1], p.x - center[0])

/** The point a share of the way along: 0 is the start and 1 is the end. */
export function pointAt(edge: Edge, share: number): Point {
  if (isArc(edge)) return onArc(edge, edge.start + edge.sweep * share)
  const { a, b } = edge
  return share === 1 ? toPoint(b) : { x: a[0] + (b[0] - a[0]) * share, y: a[1] + (b[1] - a[1]) * share }
}

/** The opposite of `pointAt`, for the endless line or the whole circle. On an arc the share is never below 0. */
export function shareOf(edge: Edge, p: Point): number {
  if (isArc(edge)) {
    const passed = ((((angleTo(edge, p) - edge.start) * Math.sign(edge.sweep)) % TURN) + TURN) % TURN
    return passed >= TURN - ROUNDING ? 0 : passed / Math.abs(edge.sweep)
  }
  const { a, b } = edge
  const [dx, dy] = [b[0] - a[0], b[1] - a[1]]
  const squared = dx * dx + dy * dy
  return squared === 0 ? 0 : ((p.x - a[0]) * dx + (p.y - a[1]) * dy) / squared
}
export const isWithin = (share: number) => share >= -ROUNDING && share <= 1 + ROUNDING
const covers = (edge: Edge, p: Point) => isWithin(shareOf(edge, p))

/** The share of the closest place on the edge itself. */
export function nearestShare(edge: Edge, p: Point): number {
  const share = shareOf(edge, p)
  if (!isArc(edge) || share <= 1) return Math.min(1, Math.max(0, share))
  return distance(p, pointAt(edge, 0)) <= distance(p, pointAt(edge, 1)) ? 0 : 1
}
export const gapTo = (edge: Edge, p: Point) => distance(p, pointAt(edge, nearestShare(edge, p)))

export const lengthOf = (edge: Edge) =>
  isArc(edge) ? edge.radius * Math.abs(edge.sweep) : Math.hypot(edge.b[0] - edge.a[0], edge.b[1] - edge.a[1])

/** The direction in which the edge runs there, with a length of 1. */
export function heading(edge: Edge, share: number): Vec {
  if (isArc(edge)) {
    const angle = edge.start + edge.sweep * share
    const way = Math.sign(edge.sweep)
    return [-Math.sin(angle) * way, Math.cos(angle) * way]
  }
  const length = lengthOf(edge)
  return [(edge.b[0] - edge.a[0]) / length, (edge.b[1] - edge.a[1]) / length]
}

/** The part of an edge between two shares. Outside 0 and 1 the edge goes on in the same way. */
export function partOf(edge: Edge, from: number, to: number): Edge {
  if (isArc(edge)) return { ...edge, start: edge.start + edge.sweep * from, sweep: edge.sweep * (to - from) }
  return { a: toVec(pointAt(edge, from)), b: toVec(pointAt(edge, to)) }
}

export const boxOf = (edge: Edge): Box =>
  isArc(edge)
    ? boxAround(toPoint(edge.center), edge.radius)
    : [Math.min(edge.a[0], edge.b[0]), Math.min(edge.a[1], edge.b[1]), Math.max(edge.a[0], edge.b[0]), Math.max(edge.a[1], edge.b[1])]

function meetLines(p: Line, q: Line): Point[] {
  const [ux, uy, vx, vy] = [p.b[0] - p.a[0], p.b[1] - p.a[1], q.b[0] - q.a[0], q.b[1] - q.a[1]]
  const cross = ux * vy - uy * vx
  if (Math.abs(cross) <= ROUNDING * Math.hypot(ux, uy) * Math.hypot(vx, vy)) return []
  return [pointAt(p, ((q.a[0] - p.a[0]) * vy - (q.a[1] - p.a[1]) * vx) / cross)]
}

function meetLineArc(line: Line, arc: Arc): Point[] {
  const length = lengthOf(line)
  if (length === 0) return []
  const center = toPoint(arc.center)
  const middle = shareOf(line, center)
  const half = arc.radius ** 2 - distance(pointAt(line, middle), center) ** 2
  if (half < 0) return []
  const step = Math.sqrt(half) / length
  return [middle - step, middle + step].map((share) => pointAt(line, share))
}

function meetArcs(p: Arc, q: Arc): Point[] {
  const apart = distance(toPoint(p.center), toPoint(q.center))
  if (apart === 0) return []
  const along = (p.radius ** 2 - q.radius ** 2 + apart ** 2) / (2 * apart)
  const half = p.radius ** 2 - along ** 2
  if (half < 0) return []
  const toward = angleTo(p, toPoint(q.center))
  const spread = Math.atan2(Math.sqrt(half), along)
  return [toward - spread, toward + spread].map((angle) => onArc(p, angle))
}

/** Where the endless lines and whole circles of two edges meet. */
export function meetings(p: Edge, q: Edge): Point[] {
  if (isArc(p)) return isArc(q) ? meetArcs(p, q) : meetLineArc(q, p)
  return isArc(q) ? meetLineArc(p, q) : meetLines(p, q)
}
/** Where `p` meets `q` when only `p` may be longer than it is. */
export const reaches = (p: Edge, q: Edge) => meetings(p, q).filter((at) => covers(q, at))
export const crossings = (p: Edge, q: Edge) => reaches(p, q).filter((at) => covers(p, at))
