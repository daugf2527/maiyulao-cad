import type { Point } from '../../../../shared/types'
import type { Guide } from './track'

/** Longer than any screen, in pixels. */
const FAR = 6000

/** The dotted lines that hold the pointer, and a small plus on each remembered point. */
export function Guides({ guides, remembered, place }: { guides: Guide[]; remembered: Point[]; place: (p: Point) => Point }) {
  return (
    <g stroke="var(--snap)" fill="none">
      {guides.map(({ from, angle }, i) => {
        const at = place(from)
        // Up is positive in a drawing and negative on the screen.
        const [x, y] = [Math.cos(angle) * FAR, -Math.sin(angle) * FAR]
        return <path key={i} d={`M${at.x - x} ${at.y - y}L${at.x + x} ${at.y + y}`} strokeDasharray="1.5 4" strokeOpacity={0.8} data-guide />
      })}
      {remembered.map((point) => {
        const { x, y } = place(point)
        return <path key={`${point.x} ${point.y}`} d={`M${x - 5} ${y}h10M${x} ${y - 5}v10`} strokeWidth={1.5} data-remembered />
      })}
    </g>
  )
}
