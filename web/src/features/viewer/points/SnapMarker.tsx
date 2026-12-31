import type { Point } from '../../../../shared/types'
import { useI18n } from '../../../i18n/useI18n'
import type { Snap, SnapKind } from './snap'
import { Tag } from './Tag'

/** AutoCAD's marker for each kind of snap, drawn around 0,0. */
const MARKS: Record<SnapKind, string> = {
  endpoint: 'M-6-6H6V6H-6Z',
  midpoint: 'M0-7L7 5H-7Z',
  center: 'M7 0A7 7 0 1 1-7 0A7 7 0 1 1 7 0Z',
  quadrant: 'M0-8L8 0L0 8L-8 0Z',
  intersection: 'M-6-6L6 6M6-6L-6 6',
  perpendicular: 'M-6-7V6H7M-6 0H0V6',
}

/** `at` is on the screen, in pixels. */
export function SnapMarker({ kind, at }: { kind: Snap['kind']; at: Point }) {
  const { t } = useI18n()
  return (
    <g transform={`translate(${at.x} ${at.y})`} data-snap={kind}>
      <path d={MARKS[kind]} fill="none" stroke="var(--snap)" strokeWidth={2} />
      <Tag x={14} y={12} look="plain">{t.snaps[kind]}</Tag>
    </g>
  )
}
