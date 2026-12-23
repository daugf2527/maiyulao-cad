import type { Box, Point, SnapGeometry, Vec } from '../../../../shared/types.ts'
import { indexBoxes } from '../../../lib/boxIndex.ts'
import { boxAround } from '../../../../shared/box.ts'

export type SnapKind = 'endpoint' | 'intersection' | 'midpoint' | 'center' | 'quadrant' | 'perpendicular'
export type Snap = { kind: SnapKind; at: Point }

type Line = { kind: 'line'; box: Box } & SnapGeometry['lines'][number]
type Arc = { kind: 'arc'; box: Box } & SnapGeometry['arcs'][number]
type Edge = Line | Arc
type End = { box: Box } & SnapGeometry['ends'][number]
export type SnapIndex = { layers: string[]; edgesIn: (area: Box) => Edge[]; endsIn: (area: Box) => End[] }

type Search = {
  /** The drawing, and what was drawn since. */
  indexes: SnapIndex[]
  /** The pointer, in world units. */
  at: Point
  /** How far from the pointer a snap may be, in world units. */
  reach: number
  /** The point before this one. Perpendicular needs it. */
  from?: Point
  hidden: ReadonlySet<string>
}

const TURN = 2 * Math.PI
/** Allowance for rounding only. It is a share of a line's length or an angle in radians, never drawing units. */
const ROUNDING = 1e-9
/** Every pair is compared for crossings. Beyond this many lines under the pointer, zooming in is the only useful answer. */
const MAX_CROSSING = 80
/** When two kinds share one place, the first one names it. */
const PRIORITY: SnapKind[] = ['endpoint', 'intersection', 'midpoint', 'center', 'quadrant', 'perpendicular']

const toPoint = ([x, y]: Vec): Point => ({ x, y })
const gap = (p: Point, q: Point) => Math.hypot(p.x - q.x, p.y - q.y)
const isCircle = (arc: Arc) => Math.abs(arc.sweep) >= TURN - ROUNDING

export function indexSnap({ layers, lines, arcs, ends }: SnapGeometry): SnapIndex {
  const edges: Edge[] = [
    ...lines.map((line): Line => {
      const { a, b } = line
      return { kind: 'line', ...line, box: [Math.min(a[0], b[0]), Math.min(a[1], b[1]), Math.max(a[0], b[0]), Math.max(a[1], b[1])] }
    }),
    ...arcs.map((arc): Arc => ({ kind: 'arc', ...arc, box: boxAround(toPoint(arc.center), arc.radius) })),
  ]
  return {
    layers,
    edgesIn: indexBoxes(edges),
    endsIn: indexBoxes(ends.map((end): End => ({ ...end, box: boxAround(toPoint(end.at), 0) }))),
  }
}

const indexes = new WeakMap<SnapGeometry, SnapIndex>()
/** Prepares a sheet the first time it is needed, and remembers it for the next command. */
export function snapIndexOf(geometry: SnapGeometry): SnapIndex {
  const index = indexes.get(geometry) ?? indexSnap(geometry)
  indexes.set(geometry, index)
  return index
}

const onArc = (arc: Arc, angle: number): Point => ({
  x: arc.center[0] + arc.radius * Math.cos(angle),
  y: arc.center[1] + arc.radius * Math.sin(angle),
})
const angleTo = (arc: Arc, p: Point) => Math.atan2(p.y - arc.center[1], p.x - arc.center[0])

function hasAngle(arc: Arc, angle: number): boolean {
  if (isCircle(arc)) return true
  const passed = ((((angle - arc.start) * Math.sign(arc.sweep)) % TURN) + TURN) % TURN
  return passed <= Math.abs(arc.sweep) + ROUNDING || passed >= TURN - ROUNDING
}

/** Where `p` falls on the endless line through a and b: 0 at a, 1 at b. */
function shareOf({ a, b }: Line, p: Point): number {
  const [dx, dy] = [b[0] - a[0], b[1] - a[1]]
  const squared = dx * dx + dy * dy
  return squared === 0 ? 0 : ((p.x - a[0]) * dx + (p.y - a[1]) * dy) / squared
}
const onLine = ({ a, b }: Line, share: number): Point => ({ x: a[0] + (b[0] - a[0]) * share, y: a[1] + (b[1] - a[1]) * share })
const isInside = (share: number) => share >= -ROUNDING && share <= 1 + ROUNDING

function distance(edge: Edge, p: Point): number {
  if (edge.kind === 'line') return gap(p, onLine(edge, Math.min(1, Math.max(0, shareOf(edge, p)))))
  if (hasAngle(edge, angleTo(edge, p))) return Math.abs(gap(p, toPoint(edge.center)) - edge.radius)
  return Math.min(gap(p, onArc(edge, edge.start)), gap(p, onArc(edge, edge.start + edge.sweep)))
}

function crossLines(p: Line, q: Line): Point[] {
  const [ux, uy, vx, vy] = [p.b[0] - p.a[0], p.b[1] - p.a[1], q.b[0] - q.a[0], q.b[1] - q.a[1]]
  const cross = ux * vy - uy * vx
  if (Math.abs(cross) <= ROUNDING * Math.hypot(ux, uy) * Math.hypot(vx, vy)) return []
  const [wx, wy] = [q.a[0] - p.a[0], q.a[1] - p.a[1]]
  const [s, t] = [(wx * vy - wy * vx) / cross, (wx * uy - wy * ux) / cross]
  return isInside(s) && isInside(t) ? [onLine(p, s)] : []
}

function crossLineArc(line: Line, arc: Arc): Point[] {
  const length = Math.hypot(line.b[0] - line.a[0], line.b[1] - line.a[1])
  if (length === 0) return []
  const middle = shareOf(line, toPoint(arc.center))
  const half = arc.radius ** 2 - gap(onLine(line, middle), toPoint(arc.center)) ** 2
  if (half < 0) return []
  const step = Math.sqrt(half) / length
  return [middle - step, middle + step].filter(isInside).map((share) => onLine(line, share)).filter((p) => hasAngle(arc, angleTo(arc, p)))
}

function crossArcs(p: Arc, q: Arc): Point[] {
  const apart = gap(toPoint(p.center), toPoint(q.center))
  if (apart === 0) return []
  const along = (p.radius ** 2 - q.radius ** 2 + apart ** 2) / (2 * apart)
  const half = p.radius ** 2 - along ** 2
  if (half < 0) return []
  const toward = angleTo(p, toPoint(q.center))
  const spread = Math.atan2(Math.sqrt(half), along)
  return [toward - spread, toward + spread].map((angle) => onArc(p, angle)).filter((c) => hasAngle(p, angleTo(p, c)) && hasAngle(q, angleTo(q, c)))
}

function crossings(p: Edge, q: Edge): Point[] {
  if (p.kind === 'line') return q.kind === 'line' ? crossLines(p, q) : crossLineArc(p, q)
  return q.kind === 'line' ? crossLineArc(q, p) : crossArcs(p, q)
}

function pointsOf(edge: Edge, from?: Point): Snap[] {
  const snap = (kind: SnapKind) => (at: Point): Snap => ({ kind, at })
  if (edge.kind === 'line') {
    const foot = from ? shareOf(edge, from) : -1
    return [
      ...[toPoint(edge.a), toPoint(edge.b)].map(snap('endpoint')),
      snap('midpoint')(onLine(edge, 0.5)),
      ...(isInside(foot) ? [snap('perpendicular')(onLine(edge, foot))] : []),
    ]
  }
  const inside = (angle: number) => hasAngle(edge, angle)
  const facing = from ? [angleTo(edge, from), angleTo(edge, from) + Math.PI] : []
  return [
    ...(isCircle(edge) ? [] : [edge.start, edge.start + edge.sweep].map((t) => snap('endpoint')(onArc(edge, t)))),
    ...(isCircle(edge) ? [] : [snap('midpoint')(onArc(edge, edge.start + edge.sweep / 2))]),
    snap('center')(toPoint(edge.center)),
    ...[0, TURN / 4, TURN / 2, (TURN * 3) / 4].filter(inside).map((t) => snap('quadrant')(onArc(edge, t))),
    ...facing.filter(inside).map((t) => snap('perpendicular')(onArc(edge, t))),
  ]
}

/** The closest exact point to the pointer. Pointing at a round line with nothing closer finds its centre, as in AutoCAD. */
export function findSnap({ indexes, at, reach, from, hidden }: Search): Snap | null {
  const area = boxAround(at, reach)
  const shownIn = <T extends { layer: number }>({ layers }: SnapIndex, items: T[]) => items.filter((item) => !hidden.has(layers[item.layer]!))
  const nearby = indexes.flatMap((index) => shownIn(index, index.edgesIn(area)))
  const touched = nearby.filter((edge) => distance(edge, at) <= reach)

  const found = nearby.flatMap((edge) => pointsOf(edge, from))
  const ends = indexes.flatMap((index) => shownIn(index, index.endsIn(area)))
  for (const end of ends) found.push({ kind: 'endpoint', at: toPoint(end.at) })
  if (touched.length <= MAX_CROSSING) {
    touched.forEach((edge, i) => {
      for (const other of touched.slice(i + 1)) {
        for (const point of crossings(edge, other)) found.push({ kind: 'intersection', at: point })
      }
    })
  }

  let best: Snap | null = null
  let bestGap = reach
  for (const snap of found) {
    const away = gap(snap.at, at)
    const tie = best !== null && Math.abs(away - bestGap) <= reach * ROUNDING
    if (tie ? PRIORITY.indexOf(snap.kind) < PRIORITY.indexOf(best!.kind) : away <= bestGap) {
      best = snap
      bestGap = Math.min(away, bestGap)
    }
  }
  if (best) return best
  const round = touched.find((edge) => edge.kind === 'arc')
  return round ? { kind: 'center', at: toPoint(round.center) } : null
}
