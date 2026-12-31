import type { Box, Edge, Point, Vec } from '../../shared/types.ts'
import { boxAround, boxOfAll, boxSize } from '../../shared/box.ts'
import { isShown, type EdgeIndex, type IndexedEdge, type LeftOut } from './edgeIndex.ts'
import { crossings, gapTo, heading, isArc, isCircle, lengthOf, nearestShare, partOf, pointAt, shareOf } from './edges.ts'
import { isInside, isWithin, splitWalk, type Loop, type Step } from './loops.ts'
import { distance } from './points.ts'

/** A closed area: the line around it, and the closed lines inside that are not part of it. */
export type Region = { outer: Loop; holes: Loop[] }

/** Ends this close to each other touch: a share of the size of the drawing, and what the CLI rounds its numbers to. */
const TOUCH = 2e-9
const ROUNDED = 2e-6
/** Two directions this close are the same, in radians. */
const SAME_WAY = 1e-6
/** Slightly up, so it does not run through the corners of a drawing full of level lines. */
const WAY: Vec = [Math.cos(0.0137), Math.sin(0.0137)]
/** The look around starts this small, as a share of the drawing, and doubles. */
const FIRST_LOOK = 1 / 256
/** After this many pieces of lines, the area is too detailed to be found while someone waits. */
const MAX_STEPS = 20_000
/** The page stands still meanwhile, so this is also the longest that it may take, in milliseconds. */
const MAX_TIME = 300

type Hit = { edge: IndexedEdge; share: number; away: number }
class TooMuch extends Error {}

/**
 * Finds the closed area around a point, as AutoCAD's “Pick internal point”. It walks along the lines next to the point
 * and always takes the turn that keeps the area on its left, so it only looks at the lines it passes.
 */
export function regionFinder(index: EdgeIndex, leftOut: LeftOut) {
  const isUsable = (edge: IndexedEdge) => isShown(index, leftOut, edge) && lengthOf(edge) > near
  const all = index.edgesIn([-Infinity, -Infinity, Infinity, Infinity])
  const size = all.length > 0 ? boxSize(boxOfAll(all.map(({ box }) => box))) : 0
  const near = size * TOUCH + ROUNDED
  const edgesNear = ([xmin, ymin, xmax, ymax]: Box) => index.edgesIn([xmin - near, ymin - near, xmax + near, ymax + near]).filter(isUsable)

  const known = new Map<IndexedEdge, number[]>()
  /** The places on an edge where another one touches or crosses it, and its own two ends. */
  const stopsOf = (edge: IndexedEdge): number[] => {
    const before = known.get(edge)
    if (before) return before
    const places = edgesNear(edge.box).flatMap((other) => {
      if (other === edge) return []
      const ends = isCircle(other) ? [] : [pointAt(other, 0), pointAt(other, 1)].filter((end) => gapTo(edge, end) <= near)
      return [...crossings(edge, other), ...ends].map((at) => nearestShare(edge, at))
    })
    const close = near / lengthOf(edge)
    const stops = [...(isCircle(edge) ? [] : [0, 1]), ...places].sort((a, b) => a - b).filter((share, i, list) => i === 0 || share - list[i - 1]! > close)
    // The end itself stays exact, also when something touches just before it.
    if (!isCircle(edge) && stops.length > 1 && 1 - stops.at(-1)! <= close) stops[stops.length - 1] = 1
    known.set(edge, stops)
    return stops
  }
  /** The next stop from a place on an edge. A circle without one is walked all the way round. */
  const stepFrom = (edge: IndexedEdge, from: number, forward: boolean): Step<IndexedEdge> => {
    const close = near / lengthOf(edge)
    const stops = stopsOf(edge)
    const next = forward ? stops.find((stop) => stop > from + close) : stops.findLast((stop) => stop < from - close)
    if (next !== undefined) return { edge, from, to: next }
    if (!isCircle(edge)) return { edge, from, to: forward ? 1 : 0 }
    const wrapped = forward ? (stops[0] ?? from) + 1 : (stops.at(-1) ?? from) - 1
    return { edge, from, to: wrapped }
  }

  /** The way that leaves a point, as an angle, and how much it bends to the left. */
  const leaving = (edge: Edge, share: number, forward: boolean) => {
    const [x, y] = heading(edge, share)
    const bend = isArc(edge) ? Math.sign(edge.sweep) / edge.radius : 0
    return forward ? { angle: Math.atan2(y, x), bend } : { angle: Math.atan2(-y, -x), bend: -bend }
  }
  /** Where the walk goes on after a step: the first way with the clock, counted from the way it came. */
  const turnAfter = ({ edge, from, to }: Step<IndexedEdge>): Step<IndexedEdge> => {
    const at = pointAt(edge, to)
    const back = leaving(edge, to, to < from)
    let best: { edge: IndexedEdge; share: number; forward: boolean; turn: number; bend: number } | null = null
    for (const next of edgesNear(boxAround(at, 0))) {
      if (gapTo(next, at) > near) continue
      const share = nearestShare(next, at)
      const length = lengthOf(next)
      for (const forward of [true, false]) {
        if (!isCircle(next) && (forward ? 1 - share : share) * length <= near) continue
        const { angle, bend } = leaving(next, share, forward)
        let turn = (((back.angle - angle) % (2 * Math.PI)) + 2 * Math.PI) % (2 * Math.PI)
        // Next to the way back, only the bend tells on which side of it this one is. The way back itself comes last.
        if (turn < SAME_WAY || turn > 2 * Math.PI - SAME_WAY) turn = back.bend - bend > SAME_WAY / size ? 0 : 2 * Math.PI
        const tie = best !== null && Math.abs(turn - best.turn) < SAME_WAY
        if (!best || (tie ? bend > best.bend : turn < best.turn)) best = { edge: next, share, forward, turn, bend }
      }
    }
    return best ? stepFrom(best.edge, best.share, best.forward) : { edge, from: to, to: from }
  }

  const search = (at: Point): Region | null => {
    let left = MAX_STEPS
    const end = performance.now() + MAX_TIME
    const count = () => {
      left -= 1
      if (left < 0 || performance.now() > end) throw new TooMuch()
    }
    const walked = new Map<IndexedEdge, Step<IndexedEdge>[]>()
    const isWalked = (edge: IndexedEdge, share: number, forward: boolean) =>
      walked.get(edge)?.some(({ from, to }) => to > from === forward && [share - 1, share, share + 1].some((s) => s >= Math.min(from, to) && s <= Math.max(from, to))) ?? false
    /** Lines that were drawn twice lie on each other. Walking along one of them counts for the others too. */
    const wasWalked = ({ edge, share }: Hit, forward: boolean) => {
      if (isWalked(edge, share, forward)) return true
      const at = pointAt(edge, share)
      const way = leaving(edge, share, forward)
      return edgesNear(boxAround(at, 0)).some((other) => {
        if (other === edge || gapTo(other, at) > near) return false
        const there = nearestShare(other, at)
        return [true, false].some((on) => {
          const { angle, bend } = leaving(other, there, on)
          const isSame = Math.abs(Math.sin((angle - way.angle) / 2)) < SAME_WAY && Math.abs(bend - way.bend) <= SAME_WAY / size
          return isSame && isWalked(other, there, on)
        })
      })
    }

    /** Walks along the area on one side of a line: on the side of `toward`. Null when this side was walked before. */
    const walk = (hit: Hit, toward: Vec): Loop[] | null => {
      const [x, y] = heading(hit.edge, hit.share)
      const forward = x * toward[1] - y * toward[0] > 0
      if (wasWalked(hit, forward)) return null
      const steps: Step<IndexedEdge>[] = []
      const places = new Map<IndexedEdge, number[]>()
      const isSame = (one: Step<IndexedEdge>, two: Step<IndexedEdge>) =>
        one.to > one.from === two.to > two.from && Math.abs(one.to - two.to) * lengthOf(one.edge) <= near
      for (let step = turnAfter(stepFrom(hit.edge, hit.share, forward)); ; step = turnAfter(step)) {
        const before = places.get(step.edge) ?? []
        // Normally this is the first step again. Lines that nearly touch can lead into a smaller round, which then counts.
        const again = before.find((i) => isSame(steps[i]!, step))
        if (again !== undefined) {
          steps.splice(0, again)
          break
        }
        places.set(step.edge, [...before, steps.length])
        steps.push(step)
        walked.set(step.edge, [...(walked.get(step.edge) ?? []), step])
        count()
      }
      return splitWalk(steps, near, partOf)
    }

    /** The lines that a straight look from a point meets between two distances, the closest first. */
    const look = (from: Point, start: number, end: number): Hit[] => {
      const on = (away: number): Vec => [from.x + WAY[0] * away, from.y + WAY[1] * away]
      const line = { a: on(start), b: on(end) }
      return edgesNear([line.a[0], line.a[1], line.b[0], line.b[1]])
        .flatMap((edge) => crossings(line, edge).map((p) => ({ edge, share: nearestShare(edge, p), away: start + shareOf(line, p) * (end - start) })))
        .sort((p, q) => p.away - q.away)
    }
    const BACK: Vec = [-WAY[0], -WAY[1]]

    const around = (): { outer: Loop; holes: Loop[] } | null => {
      // Closed lines between the point and the outline. They are walked only once, so they count from here on.
      const met: Loop[] = []
      for (let [start, end] = [0, size * FIRST_LOOK]; start <= size; [start, end] = [end, end * 2]) {
        for (const hit of look(at, start, end)) {
          const loops = walk(hit, BACK) ?? []
          const outer = loops.find((loop) => loop.area > 0 && isInside(loop, at))
          met.push(...loops.filter(({ area }) => area < 0))
          if (!outer) continue
          return { outer, holes: met.filter((hole) => isWithin(hole, outer, near) && !met.some((other) => other !== hole && isWithin(hole, other, near))) }
        }
      }
      return null
    }
    const found = around()
    if (!found) return null
    const { outer, holes } = found
    const inHole = (p: Point) => holes.some((hole) => isInside(hole, p))
    if (inHole(at)) return null

    // Whatever else is inside is found from the outline inward, so only the outermost lines become holes.
    for (const edge of edgesNear(outer.box)) {
      const middle = pointAt(edge, 0.5)
      if (walked.has(edge) || !isInside(outer, middle) || inHole(middle)) continue
      count()
      const hits = [{ edge, share: 0.5, away: 0 }, ...look(middle, 0, boxSize(outer.box))]
      const wall = hits.findIndex((hit, i) => i > 0 && !isInside(outer, pointBeyond(middle, hit.away)))
      for (const hit of hits.slice(0, wall < 0 ? undefined : wall).reverse()) {
        if (inHole(pointBeyond(middle, hit.away))) continue
        holes.push(...(walk(hit, WAY) ?? []).filter(({ area }) => area < 0))
      }
    }
    return { outer, holes }
  }
  /** Just past a line that was met. */
  const pointBeyond = ({ x, y }: Point, away: number): Point => ({ x: x + WAY[0] * (away + near * 4), y: y + WAY[1] * (away + near * 4) })

  let last: Region | null = null
  /** `busy` is an area with too many lines. */
  return (at: Point): Region | 'busy' | null => {
    // The pointer mostly stays in the same area.
    if (last && isInside(last.outer, at) && !last.holes.some((hole) => isInside(hole, at))) return last
    try {
      last = size > 0 ? search(at) : null
      return last
    } catch (error) {
      if (error instanceof TooMuch) return 'busy'
      throw error
    }
  }
}
export type RegionFinder = ReturnType<typeof regionFinder>

/** How wide the largest side is. */
export const sideOf = ({ outer: { box } }: Region) => distance({ x: box[0], y: box[1] }, { x: box[2], y: box[3] })
