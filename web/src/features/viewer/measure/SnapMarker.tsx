import type { Point } from '../../../../shared/types'
import { useI18n } from '../../../i18n/useI18n'
import { labelWidth } from './labelWidth'
import type { Snap, SnapKind } from './snap'

const FONT_SIZE = 11

/** AutoCAD's marker for each kind of snap, drawn around 0,0. */
const MARKS: Record<SnapKind, string> = {
  endpoint: 'M-6-6H6V6H-6Z',
  midpoint: 'M0-7L7 5H-7Z',
  center: 'M7 0A7 7 0 1 1-7 0A7 7 0 1 1 7 0Z',
  quadrant: 'M0-8L8 0L0 8L-8 0Z',
  intersection: 'M-6-6L6 6M6-6L-6 6',
  perpendicular: 'M-6-7V6H7M-6 0H0V6',
}

export function SnapMarker({ snap, place }: { snap: Snap; place: (p: Point) => Point }) {
  const { t } = useI18n()
  const { x, y } = place(snap.at)
  const name = t.snaps[snap.kind]
  const width = labelWidth(name, FONT_SIZE)
  return (
    <g transform={`translate(${x} ${y})`} data-snap={snap.kind}>
      <path d={MARKS[snap.kind]} fill="none" stroke="var(--snap)" strokeWidth={2} />
      <g transform="translate(14 12)">
        <rect width={width} height={18} rx={4} fill="var(--raised)" stroke="var(--line)" />
        <text x={width / 2} y={12.5} textAnchor="middle" fill="var(--ink)" fontSize={FONT_SIZE}>{name}</text>
      </g>
    </g>
  )
}
