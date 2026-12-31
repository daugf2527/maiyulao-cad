import type { Edge, Point } from '../../../../shared/types.ts'
import { isArc, pointAt } from '../../../lib/edges.ts'

/** An SVG path through some edges. An edge that starts where the one before it ended goes on in the same line. */
export function edgePath(edges: Edge[], place: (p: Point) => Point): string {
  let last = ''
  return edges.map((edge) => {
    const on = (share: number) => {
      const { x, y } = place(pointAt(edge, share))
      return `${x} ${y}`
    }
    const [start, end] = [on(0), on(1)]
    const begin = start === last ? '' : `M${start}`
    last = end
    if (!isArc(edge)) return `${begin}L${end}`
    const { center: [x, y], radius, sweep } = edge
    const size = Math.abs(place({ x: x + radius, y }).x - place({ x, y }).x)
    // Two halves, because SVG cannot draw a full turn as one arc. A drawing turns the other way round than a screen.
    const half = (to: string) => `A${size} ${size} 0 0 ${sweep > 0 ? 0 : 1} ${to}`
    return `${begin}${half(on(0.5))}${half(end)}`
  }).join('')
}
