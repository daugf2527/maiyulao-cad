import type { Cut, Edge, Point, Vec } from '../../../../shared/types.ts'
import { between, nearestOn, type Curve, type CurveFinder } from '../../../lib/curves.ts'
import { heading, lengthOf, pointAt, ROUNDING, toVec } from '../../../lib/edges.ts'
import { problem, type Outcome } from './ending.ts'

/** What happens to one object: the cuts, and what goes and comes on the screen. */
export type Part = { cuts: Cut[]; gone: Edge[]; shown: Edge[] }

const placeOn = ({ edges }: Curve, place: number) => pointAt(edges[Math.floor(place) % edges.length]!, place % 1)

/** How long the line across is, as a share of the edge it crosses, and of its place when that is far from zero. */
const SHORT = 1e-6
const FAR = 1e-9
/** A short line across a curve. In a corner it goes between both edges, so the curve really passes from one side to the other. */
function acrossAt({ edges }: Curve, place: number): [Vec, Vec] {
  const corner = Math.round(place)
  const isCorner = Math.abs(place - corner) <= ROUNDING
  const i = isCorner ? corner : Math.floor(place)
  const edge = edges[i]!
  const share = isCorner ? 0 : place - i
  const { x, y } = pointAt(edge, share)
  const after = heading(edge, share)
  const before = isCorner ? heading(edges[i - 1]!, 1) : after
  const [dx, dy] = [before[0] + after[0], before[1] + after[1]]
  // The curve goes straight back here, so its own direction is what lies across.
  const [wx, wy] = Math.hypot(dx, dy) > ROUNDING ? [-dy, dx] : after
  const size = Math.max(lengthOf(edge) * SHORT, Math.abs(x) * FAR, Math.abs(y) * FAR) / Math.hypot(wx, wy)
  return [[x - wx * size, y - wy * size], [x + wx * size, y + wy * size]]
}

/** Takes away every piece of a curve that one of these places is on. Null when nothing can be cut there. */
export function trimPieces(curve: Curve, places: number[], { cutsOf }: Pick<CurveFinder, 'cutsOf'>): Part | null {
  const { handle_hex, closed } = curve
  const end = curve.edges.length
  const stops = cutsOf(curve).map(({ place }) => place).filter((place, i, all) => i === 0 || place - all[i - 1]! > ROUNDING)
  const whole: Part = { cuts: [{ op: 'delete', handle_hex }], gone: curve.edges, shown: [] }
  if (stops.length === 0) return whole
  // One crossing does not divide a closed curve into pieces.
  if (closed && stops.length < 2) return null

  // Piece i starts at stop i. An open curve also has one before the first stop, which is -1.
  const pieceAt = (place: number) => {
    const i = stops.findLastIndex((stop) => stop <= place)
    return closed && i < 0 ? stops.length - 1 : i
  }
  const taken = new Set(places.map(pieceAt))
  if (taken.size === (closed ? stops.length : stops.length + 1)) return whole

  const before = (i: number) => (closed ? (i + stops.length - 1) % stops.length : i - 1)
  const after = (i: number) => (closed ? (i + 1) % stops.length : i + 1)
  const runs = [...taken].filter((i) => !taken.has(before(i))).map((first) => {
    let last = first
    while (taken.has(after(last))) last = after(last)
    const start = stops[first] ?? 0
    const stop = (closed ? stops[after(last)] : stops[last + 1]) ?? end
    return { start, stop: closed && stop <= start ? stop + end : stop }
  })
  // The CLI keeps the handle for the piece at the start. So the last piece goes first, and before that one the piece across the start of a closed curve.
  runs.sort((a, b) => Number(b.stop > end) - Number(a.stop > end) || b.start - a.start)
  const cutOff = ({ start, stop }: (typeof runs)[number]): Cut => {
    if (closed || (start > 0 && stop < end)) return { op: 'break', handle_hex, at: toVec(placeOn(curve, start)), to: toVec(placeOn(curve, stop)) }
    return { op: 'trim', handle_hex, across: acrossAt(curve, start > 0 ? start : stop), pick: toVec(placeOn(curve, (start + stop) / 2)) }
  }
  return { cuts: runs.map(cutOff), gone: runs.flatMap(({ start, stop }) => between(curve, start, stop)), shown: [] }
}

/** Takes away the piece under the pointer, up to the nearest crossings. Something that nothing crosses goes completely, as in AutoCAD. */
export function trim(curve: Curve, at: Point, finder: Pick<CurveFinder, 'cutsOf'>): Outcome {
  const part = trimPieces(curve, [nearestOn(curve, at).place], finder)
  if (!part) return problem('EDIT_NO_CUT')
  const { cuts, gone, shown } = part
  return { edit: { action: { op: 'cuts', cuts }, targets: [curve], sketch: { gone, shown } } }
}

/** Makes the end that is closest to the pointer longer, until it meets something. */
export function extend(curve: Curve, at: Point, { extensionOf }: Pick<CurveFinder, 'extensionOf'>): Outcome {
  const length = (from: number, to: number) => between(curve, from, to).reduce((sum, edge) => sum + lengthOf(edge), 0)
  const { place } = nearestOn(curve, at)
  const end = length(0, place) < length(place, curve.edges.length) ? 'start' : 'end'
  const extension = extensionOf(curve, end)
  if (!extension) return problem('EDIT_NO_EDGE')
  return { edit: { action: { op: 'extend', to: extension.by, end }, targets: [curve], sketch: { gone: [], shown: [extension.edge] } } }
}

/** Takes away the part between two points, or only divides the object when there is no second one. */
export function breakUp(curve: Curve, first: Point, second: Point | null): Outcome {
  const end = curve.edges.length
  const [a, b] = [nearestOn(curve, first), nearestOn(curve, second ?? first)]
  const inside = ({ place }: { place: number }) => place > ROUNDING && end - place > ROUNDING
  const divides = !second && !curve.closed && inside(a)
  // On a closed curve the part goes from the first point to the second, against the clock on a circle.
  const removes = second !== null && Math.abs(a.place - b.place) > ROUNDING && (curve.closed || (inside(a) && inside(b)))
  if (!divides && !removes) return problem('EDIT_BREAK')
  const [from, to] = curve.closed ? [a.place, b.place < a.place ? b.place + end : b.place] : [Math.min(a.place, b.place), Math.max(a.place, b.place)]
  return {
    edit: {
      action: { op: 'break', at: toVec(a.at), ...(second ? { to: toVec(b.at) } : {}) },
      targets: [curve],
      sketch: { gone: between(curve, from, to), shown: [] },
    },
  }
}
