import type { Point, Shape } from '../../../../shared/types.ts'
import { toVec } from '../../../lib/edges.ts'
import { distance } from '../../../lib/points.ts'
import { askPoint, askSize, wrongKind, type Asking } from '../changes/ask.ts'
import type { Ending } from '../changes/script.ts'

/** The CLI wants the longer half first, whichever one was drawn first. */
function ellipseOf(center: Point, end: Point, other: number): Shape {
  const half = distance(center, end)
  const [x, y] = [end.x - center.x, end.y - center.y]
  const longer = other / half
  return longer <= 1
    ? { type: 'ellipse', center: toVec(center), major_axis: [x, y], ratio: longer }
    : { type: 'ellipse', center: toVec(center), major_axis: [-y * longer, x * longer], ratio: 1 / longer }
}

export function* ellipse(): Asking<Ending | null> {
  const first = yield { prompt: 'ellipseFirst', click: 'point', options: ['center'] }
  let [center, end]: Point[] = []
  if (first.kind === 'point') {
    end = yield* askPoint({ prompt: 'ellipseSecond', from: first.at })
    center = { x: (first.at.x + end.x) / 2, y: (first.at.y + end.y) / 2 }
  } else if (first.kind === 'option') {
    center = yield* askPoint({ prompt: 'center' })
    end = yield* askPoint({ prompt: 'ellipseEnd', from: center })
  } else throw wrongKind(first)
  return { draw: [ellipseOf(center, end, Number(yield* askSize({ prompt: 'ellipseOther', from: center }, distance)))] }
}
