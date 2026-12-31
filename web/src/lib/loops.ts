import type { Box, Edge, Point } from '../../shared/types.ts'
import { boxOfAll } from '../../shared/box.ts'
import { boxOf, gapTo, isArc, pointAt } from './edges.ts'
import { distance } from './points.ts'

/** A closed line, with the edges in order. `area` is less than 0 when it runs with the clock. */
export type Loop = { edges: Edge[]; area: number; box: Box; corners: Point[] }

/** Round edges become steps of at most this many radians to tell whether a point is inside. */
const STEP = Math.PI / 36
const stepsOf = (edge: Edge) => (isArc(edge) ? Math.max(1, Math.ceil(Math.abs(edge.sweep) / STEP)) : 1)

export function loopOf(edges: Edge[]): Loop {
  const corners = edges.flatMap((edge) => {
    const steps = stepsOf(edge)
    return Array.from({ length: steps }, (_, i) => pointAt(edge, i / steps))
  })
  const [origin] = corners
  // Counted from a corner, because far from zero the products would lose their last digits.
  const straight = edges.reduce((sum, edge) => {
    const [a, b] = [pointAt(edge, 0), pointAt(edge, 1)]
    return sum + ((a.x - origin!.x) * (b.y - origin!.y) - (b.x - origin!.x) * (a.y - origin!.y)) / 2
  }, 0)
  const round = edges.reduce((sum, edge) => sum + (isArc(edge) ? (edge.radius ** 2 * (edge.sweep - Math.sin(edge.sweep))) / 2 : 0), 0)
  return { edges, area: straight + round, box: boxOfAll(edges.map(boxOf)), corners }
}

/** Whether a point is between a round edge and the straight steps that `corners` has for it. */
function isUnderArc(edge: Edge, { x, y }: Point): boolean {
  if (!isArc(edge)) return false
  const { center, radius, start, sweep } = edge
  const away = distance({ x, y }, { x: center[0], y: center[1] })
  if (away >= radius || away < radius * Math.cos(STEP / 2)) return false
  const turn = (Math.atan2(y - center[1], x - center[0]) - start) * Math.sign(sweep)
  const along = ((turn % (2 * Math.PI)) + 2 * Math.PI) % (2 * Math.PI)
  if (along >= Math.abs(sweep)) return false
  const step = Math.abs(sweep) / stepsOf(edge)
  return away * Math.cos(along - (Math.floor(along / step) + 0.5) * step) > radius * Math.cos(step / 2)
}

export function isInside({ box, corners, edges }: Loop, { x, y }: Point): boolean {
  if (x < box[0] || x > box[2] || y < box[1] || y > box[3]) return false
  let inside = false
  for (let i = 0, j = corners.length - 1; i < corners.length; j = i, i += 1) {
    const [a, b] = [corners[i]!, corners[j]!]
    if (a.y > y !== b.y > y && x < ((b.x - a.x) * (y - a.y)) / (b.y - a.y) + a.x) inside = !inside
  }
  return edges.some((edge) => isUnderArc(edge, { x, y })) ? !inside : inside
}

/** Whether a closed line is inside another one. The two may touch, so a place that is not on the other one decides. */
export function isWithin(loop: Loop, other: Loop, near: number): boolean {
  const isFree = (p: Point) => other.edges.every((edge) => gapTo(edge, p) > near)
  const place = loop.corners.find(isFree) ?? loop.edges.map((edge) => pointAt(edge, 0.5)).find(isFree)
  return place !== undefined && isInside(other, place)
}

/** One piece of an edge, from one share to another. It runs against the edge when `to` is less than `from`. */
export type Step<E extends Edge = Edge> = { edge: E; from: number; to: number }

/**
 * Takes a closed walk apart wherever it comes back to a place where it was before. A line that leads nowhere is walked
 * there and back, so it becomes a loop without an area, which is left out here.
 */
export function splitWalk<E extends Edge>(walk: Step<E>[], near: number, partOf: (edge: E, from: number, to: number) => Edge): Loop[] {
  const loops: Loop[] = []
  const open: (Step<E> & { start: Point })[] = []
  const close = (steps: Step<E>[]) => {
    // Pieces of one edge become one piece again, so the outline has no needless corners.
    const pieces: Step<E>[] = []
    for (const { edge, from, to } of steps) {
      const last = pieces.at(-1)
      if (last?.edge === edge && last.to === from) pieces[pieces.length - 1] = { edge, from: last.from, to }
      else pieces.push({ edge, from, to })
    }
    // The walk can start halfway along an edge, which then also is the last one.
    const [first, last] = [pieces[0]!, pieces.at(-1)!]
    if (pieces.length > 1 && first.edge === last.edge && last.to === first.from) pieces.splice(0, 1, { ...first, from: pieces.pop()!.from })
    const loop = loopOf(pieces.map(({ edge, from, to }) => partOf(edge, from, to)))
    const [xmin, ymin, xmax, ymax] = loop.box
    if (Math.abs(loop.area) > near * Math.max(xmax - xmin, ymax - ymin)) loops.push(loop)
  }
  for (const step of walk) {
    open.push({ ...step, start: pointAt(step.edge, step.from) })
    const end = pointAt(step.edge, step.to)
    const again = open.findLastIndex(({ start }) => distance(start, end) <= near)
    if (again >= 0) close(open.splice(again))
  }
  return loops
}
