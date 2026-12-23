import type { Point } from '../../../../shared/types'
import { useI18n } from '../../../i18n/useI18n'
import type { Units } from '../../../lib/types'
import { labelWidth } from './labelWidth'

const FONT_SIZE = 11.5

export function Ruler({ points, place, units }: { points: Point[]; place: (p: Point) => Point; units?: Units }) {
  const { fmt } = useI18n()
  const [from, to] = points
  if (!from) return null
  const a = place(from)
  if (!to) return <Dot at={a} />
  const b = place(to)
  const label = fmt.length(Math.hypot(to.x - from.x, to.y - from.y), units)
  const width = labelWidth(label, FONT_SIZE)
  return (
    <g>
      <line x1={a.x} y1={a.y} x2={b.x} y2={b.y} stroke="var(--accent)" strokeWidth={1.5} />
      <Dot at={a} />
      <Dot at={b} />
      <g transform={`translate(${(a.x + b.x) / 2 - width / 2} ${(a.y + b.y) / 2 - 28})`}>
        <rect width={width} height={20} rx={5} fill="var(--accent)" />
        <text x={width / 2} y={14} textAnchor="middle" fill="var(--on-accent)" fontSize={FONT_SIZE} fontWeight={600} className="font-mono">
          {label}
        </text>
      </g>
    </g>
  )
}

const Dot = ({ at }: { at: Point }) => <circle cx={at.x} cy={at.y} r={3} fill="var(--accent)" />
