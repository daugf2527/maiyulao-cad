import type { Point } from '../../../../shared/types'
import type { Snap, SnapKind } from './snap'

/** AutoCAD's marker for each kind of snap, drawn around 0,0. */
const MARKS: Record<SnapKind, { name: string; path: string }> = {
  endpoint: { name: 'Endpoint', path: 'M-6-6H6V6H-6Z' },
  midpoint: { name: 'Midpoint', path: 'M0-7L7 5H-7Z' },
  center: { name: 'Center', path: 'M7 0A7 7 0 1 1-7 0A7 7 0 1 1 7 0Z' },
  quadrant: { name: 'Quadrant', path: 'M0-8L8 0L0 8L-8 0Z' },
  intersection: { name: 'Intersection', path: 'M-6-6L6 6M6-6L-6 6' },
  perpendicular: { name: 'Perpendicular', path: 'M-6-7V6H7M-6 0H0V6' },
}

export function SnapMarker({ snap, place }: { snap: Snap; place: (p: Point) => Point }) {
  const { x, y } = place(snap.at)
  const { name, path } = MARKS[snap.kind]
  const width = name.length * 6.2 + 12
  return (
    <g transform={`translate(${x} ${y})`} data-snap={snap.kind}>
      <path d={path} fill="none" stroke="var(--snap)" strokeWidth={2} />
      <g transform="translate(14 12)">
        <rect width={width} height={18} rx={4} fill="var(--raised)" stroke="var(--line)" />
        <text x={width / 2} y={12.5} textAnchor="middle" fill="var(--ink)" fontSize={11}>{name}</text>
      </g>
    </g>
  )
}
