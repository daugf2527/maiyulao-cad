import type { Point } from '../../../../shared/types'

type Props = {
  /** Both on the screen, in pixels. */
  from: Point
  to: Point | null
  /** For a line that only helps, and is not the thing being measured. */
  dashed?: boolean
}

/** The line from the first point to the pointer. */
export const Ruler = ({ from, to, dashed }: Props) => (
  <g stroke="var(--accent)">
    {to && <line x1={from.x} y1={from.y} x2={to.x} y2={to.y} strokeWidth={dashed ? 1 : 1.5} strokeDasharray={dashed ? '5 4' : undefined} />}
    <Dot at={from} />
    {to && <Dot at={to} />}
  </g>
)

const Dot = ({ at }: { at: Point }) => <circle cx={at.x} cy={at.y} r={3} stroke="none" fill="var(--accent)" />
