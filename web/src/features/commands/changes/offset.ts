import type { Edge, Point } from '../../../../shared/types.ts'
import { nearestOn, type Curve, type Near } from '../../../lib/curves.ts'
import { angleTo, heading, isArc, lengthOf, meetings, nearestShare, partOf, pointAt, ROUNDING, shareOf, toPoint, toVec } from '../../../lib/edges.ts'
import { distance, turnOf } from '../../../lib/points.ts'
import { problem, type Outcome } from './ending.ts'

const crossOf = ([ax, ay]: [number, number], [bx, by]: [number, number]) => ax * by - ay * bx

/** True when a point is on the left of a curve, seen in the direction that it runs. */
function isLeft({ edges, closed }: Curve, at: Point, place: number): boolean {
  const count = edges.length
  const index = Math.min(count - 1, Math.floor(place))
  const share = place - index
  const atCorner = Math.min(share, 1 - share) <= ROUNDING
  const corner = Math.round(place)
  if (atCorner && (closed || (corner > 0 && corner < count))) {
    const bend = crossOf(heading(edges[(corner - 1 + count) % count]!, 1), heading(edges[corner % count]!, 0))
    // The point nearest to a corner is always on its outer side.
    if (Math.abs(bend) > ROUNDING) return bend < 0
  }
  const foot = pointAt(edges[index]!, share)
  return crossOf(heading(edges[index]!, share), [at.x - foot.x, at.y - foot.y]) > 0
}

/** The edge itself, `by` to the left. Null when an arc would shrink to nothing. */
function moved(edge: Edge, by: number): Edge | null {
  if (isArc(edge)) {
    const radius = edge.radius - Math.sign(edge.sweep) * by
    return radius > 0 ? { ...edge, radius } : null
  }
  const [dx, dy] = heading(edge, 0)
  return { a: [edge.a[0] - dy * by, edge.a[1] + dx * by], b: [edge.b[0] - dy * by, edge.b[1] + dx * by] }
}

/**
 * The parallel line, for the preview. Outer corners are round, as the CLI makes them (`offset` in cut.rs).
 * Null when edges disappear on the way, because only the CLI works that out.
 */
export function parallel({ edges, closed }: Pick<Curve, 'edges' | 'closed'>, by: number): Edge[] | null {
  const lines = edges.map((edge) => moved(edge, by))
  const parts = lines.map(() => ({ from: 0, to: 1 }))
  const corners: (Edge | null)[] = lines.map(() => null)
  for (let i = 0; i < edges.length - (closed ? 0 : 1); i += 1) {
    const j = (i + 1) % edges.length
    const [line, next] = [lines[i], lines[j]]
    if (!line || !next) return null
    const [end, start] = [pointAt(line, 1), pointAt(next, 0)]
    if (distance(end, start) <= ROUNDING * Math.abs(by)) continue
    const corner = pointAt(edges[i]!, 1)
    if (crossOf(heading(edges[i]!, 1), heading(edges[j]!, 0)) * by < 0) {
      const round = { center: toVec(corner), radius: Math.abs(by), start: 0, sweep: 0 }
      const from = angleTo(round, end)
      corners[i] = { ...round, start: from, sweep: turnOf(angleTo(round, start) - from) }
      continue
    }
    const [meeting] = meetings(line, next).sort((p, q) => distance(p, corner) - distance(q, corner))
    if (!meeting) return null
    parts[i]!.to = shareOf(line, meeting)
    parts[j]!.from = shareOf(next, meeting)
  }
  if (parts.some(({ from, to }) => to - from <= ROUNDING)) return null
  return lines.flatMap((line, i) => (line ? [partOf(line, parts[i]!.from, parts[i]!.to), ...(corners[i] ? [corners[i]] : [])] : []))
}

/**
 * How far to the left an open end must move, so that its endless line or whole circle goes through a point beyond it.
 * The gap to the end itself would be too long. Below 0 is to the right, and 0 when the point is already on that line
 * or circle. Null for any other point, and for an end without a length, which has no direction.
 */
function pastEnd({ edges, closed }: Curve, at: Point, place: number): number | null {
  const edge = place === 0 ? edges[0]! : edges.at(-1)!
  if (closed || (place > 0 && place < edges.length) || lengthOf(edge) === 0) return null
  const [left, size] = isArc(edge)
    ? [(edge.radius - distance(toPoint(edge.center), at)) * Math.sign(edge.sweep), edge.radius]
    : [crossOf(heading(edge, 0), [at.x - edge.a[0], at.y - edge.a[1]]), lengthOf(edge)]
  return Math.abs(left) <= ROUNDING * size ? 0 : left
}

/** How far to the left the copy must be to go through a point. Below 0 is to the right, and 0 when it cannot go through it. */
function through(curve: Curve, at: Point, near: Near): number {
  const leftOf = (place: number) => pastEnd(curve, at, place) ?? (isLeft(curve, at, place) ? near.gap : -near.gap)
  const left = leftOf(near.place)
  if (left !== 0) return left
  // Another part of the object can touch this end, as in a rectangle that is not marked as closed. Its copy may still get there.
  for (const [i, edge] of curve.edges.entries()) {
    const share = nearestShare(edge, at)
    const other = distance(pointAt(edge, share), near.at) <= ROUNDING * near.gap ? leftOf(i + share) : 0
    if (other !== 0) return other
  }
  return 0
}

/** A copy beside the object, on the side of `at`. Without a distance it goes through that point. */
export function offset(curve: Curve, at: Point, by: number | null): Outcome {
  const near = nearestOn(curve, at)
  const [edge] = curve.edges
  if (!edge || near.gap === 0) return problem('EDIT_OFFSET')
  const beside = by === null ? through(curve, at, near) : isLeft(curve, at, near.place) ? by : -by
  const size = Math.abs(beside)
  if (size === 0) return problem('EDIT_OFFSET')
  const round = isArc(edge) && curve.etype !== 'LWPOLYLINE'
  if (round) {
    const inside = distance(toPoint(edge.center), at) < edge.radius
    const radius = edge.radius + (inside ? -size : size)
    if (radius <= 0) return problem('EDIT_OFFSET')
    return {
      edit: {
        action: { op: 'offset', distance: size, side: inside ? 'inside' : 'outside' },
        targets: [curve],
        sketch: { gone: [], shown: [{ ...edge, radius }] },
      },
    }
  }
  return {
    edit: {
      action: { op: 'offset', distance: size, side: beside > 0 ? 'left' : 'right' },
      targets: [curve],
      sketch: { gone: [], shown: parallel(curve, beside) ?? [] },
    },
  }
}
