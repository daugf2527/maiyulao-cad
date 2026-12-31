import type { Dimension, Edge, Point } from '../../../../shared/types.ts'
import { nearestOn } from '../../../lib/curves.ts'
import { angleSize, axisFor, roundSize, straightSize } from '../../../lib/dimensions.ts'
import { isArc, toPoint } from '../../../lib/edges.ts'
import { askPick, askPoint, wrongKind, type Asking } from '../changes/ask.ts'
import { problem } from '../changes/ending.ts'
import type { Context, Ending, Picked } from '../changes/script.ts'

type Sizing = Asking<Ending | null>

const drawn = (size: Dimension | null): Ending => (size ? { draw: [size] } : problem('EDIT_NO_SIZE'))
/** The part of an object that was clicked. A polyline has several. */
function edgeAt({ curve, at }: Picked): Edge {
  const { place } = nearestOn(curve, at)
  return curve.edges[Math.min(curve.edges.length - 1, Math.floor(place))]!
}

/** A size between two points. A linear one is straight across or straight up, wherever the pointer goes. */
export function* straight(kind: 'linear' | 'aligned', { dimStyle }: Context, first?: Point): Sizing {
  const from = first ?? (yield* askPoint({ prompt: 'sizeFirst' }))
  const to = yield* askPoint({ prompt: 'sizeSecond', from })
  let axis: 'x' | 'y' | null = null
  for (;;) {
    const answer = yield { prompt: 'sizeLine', click: 'point', from: to, bare: true, options: kind === 'linear' ? ['horizontal', 'vertical'] : [] }
    if (answer.kind === 'point') return drawn(straightSize(from, to, answer.at, kind === 'linear' ? (axis ?? axisFor(from, to, answer.at)) : null, dimStyle))
    if (answer.kind !== 'option') throw wrongKind(answer)
    axis = answer.id === 'horizontal' ? 'x' : 'y'
  }
}

export function* radial(mode: 'radius' | 'diameter', { dimStyle }: Context): Sizing {
  const edge = edgeAt(yield* askPick({ prompt: 'sizeRound' }))
  if (!isArc(edge)) return problem('EDIT_NOT_ROUND')
  return drawn(roundSize(mode, edge, yield* askPoint({ prompt: 'sizeLine', from: toPoint(edge.center), bare: true }), dimStyle))
}

export function* angular({ dimStyle }: Context): Sizing {
  const one = edgeAt(yield* askPick({ prompt: 'sizeSide' }))
  if (isArc(one)) return problem('EDIT_NOT_STRAIGHT')
  const two = edgeAt(yield* askPick({ prompt: 'sizeSideOther' }))
  if (isArc(two)) return problem('EDIT_NOT_STRAIGHT')
  // The pointer is only asked for a place when the two lines meet at all.
  if (!angleSize(one, two, toPoint(one.a), dimStyle) && !angleSize(one, two, toPoint(one.b), dimStyle)) return problem('EDIT_NO_CORNER')
  return drawn(angleSize(one, two, yield* askPoint({ prompt: 'sizeLine' }), dimStyle))
}

/** AutoCAD's DIM: two points give a linear size, and the other kinds are one letter away. */
export function* dimension(context: Context): Sizing {
  const answer = yield { prompt: 'sizeFirst', click: 'point', options: ['aligned', 'radius', 'diameter', 'angular'] }
  if (answer.kind === 'point') return yield* straight('linear', context, answer.at)
  if (answer.kind !== 'option') throw wrongKind(answer)
  if (answer.id === 'angular') return yield* angular(context)
  if (answer.id === 'radius' || answer.id === 'diameter') return yield* radial(answer.id, context)
  return yield* straight('aligned', context)
}
