import type { Point, Shape } from '../../../../shared/types.ts'
import { toVec } from '../../../lib/edges.ts'
import { LINE_SPACING } from '../../../lib/textSpacing.ts'
import { askPoint, optionOf, wrongKind, type Asking } from '../changes/ask.ts'
import type { Context, Ending, Write } from '../changes/script.ts'

/** Between the end of the line and the text, as a share of the text height. */
const GAP = 0.4

/** An arrow with a line, and a text at the end of it. The text stands on the side that the line runs to. */
export function* leader({ dimStyle, textHeight }: Context): Asking<Ending | null> {
  // As high as the text of a size, but never too small to read, as many drawings only have a style for paper size.
  const height = Math.max(dimStyle.height, textHeight)
  const points: Point[] = [yield* askPoint({ prompt: 'leaderFirst' })]
  const line = (): Shape => ({ type: 'leader', points: points.map(toVec), style: dimStyle.name })
  for (;;) {
    const ready = points.length > 1
    const answer = yield {
      prompt: 'leaderNext', click: 'point', from: points.at(-1), bare: ready, steps: true,
      ...(ready ? { options: ['text', 'noText', 'undo'], offer: optionOf('text'), draws: [line()] } : {}),
    }
    if (answer.kind === 'point') points.push(answer.at)
    else if (answer.kind !== 'option') throw wrongKind(answer)
    else if (answer.id === 'noText') return { draw: [line()] }
    else break
  }

  const [before, end] = points.slice(-2) as [Point, Point]
  const right = end.x >= before.x
  const texts: Shape[] = []
  for (let i = 0; ; i += 1) {
    const write: Write = {
      at: { x: end.x + (right ? GAP : -GAP) * height, y: end.y - i * height * LINE_SPACING },
      height, justify: right ? 'ML' : 'MR',
    }
    const draws = [line(), ...texts]
    const answer = yield { prompt: 'textLine', write, draws }
    if (answer.kind !== 'text') throw wrongKind(answer)
    if (answer.value.trim() === '') return { draw: draws }
    texts.push({ type: 'text', at: toVec(write.at), value: answer.value, height: write.height, rotation_deg: 0, justify: write.justify })
  }
}
