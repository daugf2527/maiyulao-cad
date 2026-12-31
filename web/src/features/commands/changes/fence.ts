import type { Point } from '../../../../shared/types.ts'
import { nearestOn, type Curve, type CurveFinder } from '../../../lib/curves.ts'
import type { Edit } from '../../../lib/types.ts'
import { extend, trimPieces, type Part } from './cutting.ts'

/** A line that was dragged over, and where. */
export type Crossed = { curve: Curve; at: Point }

const joined = (parts: Part[]): Part => ({ cuts: parts.flatMap(({ cuts }) => cuts), gone: parts.flatMap(({ gone }) => gone), shown: parts.flatMap(({ shown }) => shown) })

/** Makes the ends longer that are closest to where the drag went over. */
function extendEnds(curve: Curve, points: Point[], finder: CurveFinder): Part | null {
  const parts = new Map<string, Part>()
  for (const at of points) {
    const outcome = extend(curve, at, finder)
    if (!('edit' in outcome) || outcome.edit.action.op !== 'extend') continue
    const { action, sketch } = outcome.edit
    parts.set(action.end, { cuts: [{ ...action, handle_hex: curve.handle_hex }], gone: [], shown: sketch?.shown ?? [] })
  }
  return parts.size > 0 ? joined([...parts.values()]) : null
}

/** What dragging over these lines does, as one change. Null when there is nothing to cut or extend. */
export function cutAll(kind: 'trim' | 'extend', crossed: Crossed[], finder: CurveFinder): Edit | null {
  const curves = new Map<Curve, Point[]>()
  for (const { curve, at } of crossed) curves.set(curve, [...(curves.get(curve) ?? []), at])
  const changed = [...curves].flatMap(([curve, points]) => {
    const part = kind === 'trim' ? trimPieces(curve, points.map((at) => nearestOn(curve, at).place), finder) : extendEnds(curve, points, finder)
    return part ? [{ curve, part }] : []
  })
  if (changed.length === 0) return null
  const { cuts, gone, shown } = joined(changed.map(({ part }) => part))
  return { action: { op: 'cuts', cuts }, targets: changed.map(({ curve }) => curve), sketch: { gone, shown } }
}
