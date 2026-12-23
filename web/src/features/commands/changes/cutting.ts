import type { Point } from '../../../../shared/types.ts'
import { between, nearestOn, type Curve, type CurveFinder } from '../../../lib/curves.ts'
import { lengthOf, ROUNDING, toVec } from '../../../lib/edges.ts'
import { problem, type Outcome } from './ending.ts'

/** Takes away the piece under the pointer, up to the nearest crossings. Something that nothing crosses goes completely, as in AutoCAD. */
export function trim(curve: Curve, at: Point, { cutsOf }: Pick<CurveFinder, 'cutsOf'>): Outcome {
  const cuts = cutsOf(curve)
  const end = curve.edges.length
  if (cuts.length === 0) return { edit: { action: { op: 'delete' }, targets: [curve], sketch: { gone: curve.edges, shown: [] } } }
  const { place } = nearestOn(curve, at)
  let [before, after] = [cuts.findLast((cut) => cut.place < place), cuts.find((cut) => cut.place > place)]
  if (curve.closed) {
    before ??= { ...cuts.at(-1)!, place: cuts.at(-1)!.place - end }
    after ??= { ...cuts[0]!, place: cuts[0]!.place + end }
    // One crossing does not divide a closed curve into pieces.
    if (after.place - before.place >= end - ROUNDING) return problem('EDIT_NO_CUT')
  }
  const from = before?.place ?? 0
  const to = after?.place ?? end
  const gone = from < 0 ? between(curve, from + end, to + end) : between(curve, from, to)
  const against = [...new Set([before, after].flatMap((cut) => (cut ? [cut.by] : [])))]
  return { edit: { action: { op: 'trim', against, pick: toVec(at) }, targets: [curve], sketch: { gone, shown: [] } } }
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
