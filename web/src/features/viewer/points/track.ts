import type { Point } from '../../../../shared/types.ts'
import { distance } from '../../../lib/points.ts'

/** An endless line that the pointer can hold on to. The angle is in radians. */
export type Guide = { from: Point; angle: number }
/** Where the pointer holds, and the guides that put it there. */
export type Tracked = { at: Point; guides: Guide[] }

const TURN = 2 * Math.PI
/** Guides that are closer than this to parallel never really cross. */
const PARALLEL = 1e-9

export function project({ from, angle }: Guide, p: Point): Point {
  const [ux, uy] = [Math.cos(angle), Math.sin(angle)]
  const along = (p.x - from.x) * ux + (p.y - from.y) * uy
  return { x: from.x + along * ux, y: from.y + along * uy }
}

export function cross(p: Guide, q: Guide): Point | null {
  const turn = Math.sin(q.angle - p.angle)
  if (Math.abs(turn) < PARALLEL) return null
  const along = ((q.from.x - p.from.x) * Math.sin(q.angle) - (q.from.y - p.from.y) * Math.cos(q.angle)) / turn
  return { x: p.from.x + along * Math.cos(p.angle), y: p.from.y + along * Math.sin(p.angle) }
}

/** The polar guide that points closest to `at`. `step` is in degrees. */
export function polarGuide(from: Point, at: Point, step: number): Guide {
  const size = (step / 360) * TURN
  return { from, angle: Math.round(Math.atan2(at.y - from.y, at.x - from.x) / size) * size }
}

/**
 * Holds the pointer on the guides near it: where two of them cross, or else on the closest one.
 * `fixed` is ortho's line. The pointer never leaves that one, whatever the distance.
 */
export function track(guides: Guide[], at: Point, reach: number, fixed?: Guide): Tracked | null {
  // Right at its own start every direction is close, so a guide says nothing there.
  const near = guides.filter((guide) => distance(guide.from, at) > reach && distance(project(guide, at), at) <= reach)
  const pairs = fixed ? guides.map((guide) => [fixed, guide]) : near.flatMap((p, i) => near.slice(i + 1).map((q) => [p, q]))
  const place = fixed ? project(fixed, at) : at
  let best: Tracked | null = null
  const offer = (point: Point | null, by: Guide[]) => {
    if (point && distance(point, place) <= (best ? distance(best.at, place) : reach)) best = { at: point, guides: by }
  }
  for (const [p, q] of pairs) offer(cross(p!, q!), [p!, q!])
  if (best) return best
  if (fixed) return { at: place, guides: [] }
  for (const guide of near) offer(project(guide, at), [guide])
  return best
}
