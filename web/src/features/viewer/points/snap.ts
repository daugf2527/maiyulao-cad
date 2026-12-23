import type { Edge, Point } from '../../../../shared/types.ts'
import { boxAround } from '../../../../shared/box.ts'
import { isShown, type EdgeIndex, type LeftOut } from '../../../lib/edgeIndex.ts'
import { angleTo, crossings, gapTo, isArc, isCircle, isWithin, onArc, pointAt, ROUNDING, shareOf, toPoint } from '../../../lib/edges.ts'
import { distance } from '../../../lib/points.ts'

export type SnapKind = 'endpoint' | 'intersection' | 'midpoint' | 'center' | 'quadrant' | 'perpendicular'
export type Snap = { kind: SnapKind; at: Point }

type Search = {
  /** The drawing, and what was drawn since. */
  indexes: EdgeIndex[]
  /** The pointer, in world units. */
  at: Point
  /** How far from the pointer a snap may be, in world units. */
  reach: number
  /** The point before this one. Perpendicular needs it. */
  from?: Point
  leftOut: LeftOut
}

const TURN = 2 * Math.PI
/** Every pair is compared for crossings. Beyond this many lines under the pointer, zooming in is the only useful answer. */
const MAX_CROSSING = 80
/** When two kinds share one place, the first one names it. */
const PRIORITY: SnapKind[] = ['endpoint', 'intersection', 'midpoint', 'center', 'quadrant', 'perpendicular']

function pointsOf(edge: Edge, from?: Point): Snap[] {
  const snap = (kind: SnapKind) => (at: Point): Snap => ({ kind, at })
  const ends = isCircle(edge) ? [] : [...[0, 1].map((share) => snap('endpoint')(pointAt(edge, share))), snap('midpoint')(pointAt(edge, 0.5))]
  if (!isArc(edge)) {
    const foot = from ? shareOf(edge, from) : -1
    return [...ends, ...(isWithin(foot) ? [snap('perpendicular')(pointAt(edge, foot))] : [])]
  }
  const covered = (angle: number) => isWithin(shareOf(edge, onArc(edge, angle)))
  const facing = from ? [angleTo(edge, from), angleTo(edge, from) + Math.PI] : []
  return [
    ...ends,
    snap('center')(toPoint(edge.center)),
    ...[0, TURN / 4, TURN / 2, (TURN * 3) / 4].filter(covered).map((angle) => snap('quadrant')(onArc(edge, angle))),
    ...facing.filter(covered).map((angle) => snap('perpendicular')(onArc(edge, angle))),
  ]
}

/** The closest exact point to the pointer. Pointing at a round line with nothing closer finds its centre, as in AutoCAD. */
export function findSnap({ indexes, at, reach, from, leftOut }: Search): Snap | null {
  const area = boxAround(at, reach)
  const nearby = indexes.flatMap((index) => index.edgesIn(area).filter((edge) => isShown(index, leftOut, edge)))
  const touched = nearby.filter((edge) => gapTo(edge, at) <= reach)

  const found = nearby.flatMap((edge) => pointsOf(edge, from))
  const ends = indexes.flatMap((index) => index.endsIn(area).filter((end) => isShown(index, leftOut, end)))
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
    const away = distance(snap.at, at)
    const tie = best !== null && Math.abs(away - bestGap) <= reach * ROUNDING
    if (tie ? PRIORITY.indexOf(snap.kind) < PRIORITY.indexOf(best!.kind) : away <= bestGap) {
      best = snap
      bestGap = Math.min(away, bestGap)
    }
  }
  if (best) return best
  const round = touched.find(isArc)
  return round ? { kind: 'center', at: toPoint(round.center) } : null
}
