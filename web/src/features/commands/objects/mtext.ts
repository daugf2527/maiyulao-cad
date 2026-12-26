import type { Point, Shape } from '../../../../shared/types.ts'
import { toVec } from '../../../lib/edges.ts'
import { distance } from '../../../lib/points.ts'
import { askPoint, askSize, offering, wrongKind, type Asking } from '../changes/ask.ts'
import type { Context, Ending, Settings } from '../changes/script.ts'

/** Text with as many lines as it needs, in a box that is as wide as the two corners are apart. */
export function* mtext({ textHeight }: Context, settings: Settings): Asking<Ending | null> {
  const from = yield* askPoint({ prompt: 'corner' })
  let to: Point | null = null
  while (!to) {
    const answer = yield { prompt: 'otherCorner', from, click: 'point', box: true, bare: true, options: ['height'] }
    if (answer.kind === 'point') to = answer.at
    else if (answer.kind !== 'option') throw wrongKind(answer)
    else settings.textHeight = Number(yield* askSize({ prompt: 'textHeight', ...offering(settings.textHeight ?? textHeight) }, distance))
  }
  const height = settings.textHeight ?? textHeight
  const [left, right] = [Math.min(from.x, to.x), Math.max(from.x, to.x)]
  const [low, high] = [Math.min(from.y, to.y), Math.max(from.y, to.y)]
  const at = { x: left, y: high }
  const box: Shape = { type: 'polyline', points: [[left, high], [right, high], [right, low], [left, low]], bulges: [0, 0, 0, 0], closed: true }
  const answer = yield { prompt: 'paragraph', write: { at, height, justify: 'TL', width: right - left }, draws: [box] }
  if (answer.kind !== 'text') throw wrongKind(answer)
  if (answer.value.trim() === '') return null
  return { draw: [{ type: 'mtext', at: toVec(at), value: answer.value, height, width: right - left }] }
}
