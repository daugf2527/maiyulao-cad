import { memo } from 'react'
import type { Point, Vec } from '../../../../shared/types'
import type { Area } from '../canvas/useGestures'
import type { Mark, Tone } from './focus'
import { markPaths } from './markPaths'

type Place = (p: Point) => Point

const TONES: Record<Tone, string> = {
  accent: 'var(--accent)', warn: 'var(--warn)', added: 'var(--good)', removed: 'var(--bad)',
}

const path = (points: Vec[], place: Place) =>
  points.map(([x, y]) => place({ x, y })).map((p) => `${p.x},${p.y}`).join(' ')

type Props = { marks: Mark[]; room: Vec[] | null; place: Place }

export const Highlights = memo(function Highlights({ marks, room, place }: Props) {
  return (
    <>
      {room && <polygon points={path(room, place)} fill="var(--accent)" fillOpacity={0.28} stroke="var(--accent)" strokeWidth={2} />}
      {markPaths(marks, place).map((group) => (
        <path
          key={group.key}
          d={group.d}
          fill={TONES[group.tone]}
          fillOpacity={group.dashed ? 0.06 : 0.2}
          stroke={TONES[group.tone]}
          strokeWidth={1.5}
          strokeLinejoin="round"
          strokeDasharray={group.dashed ? '6 4' : undefined}
        />
      ))}
    </>
  )
})

/** Blue with a solid edge selects what is fully inside. Green with a dashed edge also selects what it touches. */
export function SelectArea({ area, place }: { area: Area; place: Place }) {
  const from = place(area.from)
  const to = place(area.to)
  const crossing = to.x < from.x
  const color = crossing ? 'var(--crossing)' : 'var(--window)'
  return (
    <rect
      x={Math.min(from.x, to.x)}
      y={Math.min(from.y, to.y)}
      width={Math.abs(to.x - from.x)}
      height={Math.abs(to.y - from.y)}
      fill={color}
      fillOpacity={0.16}
      stroke={color}
      strokeDasharray={crossing ? '5 4' : undefined}
    />
  )
}
