import type { Point } from '../../../../shared/types'

type Props = {
  /** Both on the screen, in pixels. */
  from: Point
  to: Point | null
}

/** The line from the first point to the pointer. */
export const Ruler = ({ from, to }: Props) => (
  <g stroke="var(--accent)">
    {to && <line x1={from.x} y1={from.y} x2={to.x} y2={to.y} strokeWidth={1.5} />}
    <Dot at={from} />
    {to && <Dot at={to} />}
  </g>
)

const Dot = ({ at }: { at: Point }) => <circle cx={at.x} cy={at.y} r={3} stroke="none" fill="var(--accent)" />
