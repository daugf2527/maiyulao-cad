import { memo } from 'react'
import type { Point, Vec } from '../../../../shared/types'
import type { Area } from '../canvas/useGestures'
import type { Mark, Tone } from './focus'

type Place = (p: Point) => Point

const MAX_MARKS = 1500
const GAP = 3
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
      {marks.slice(0, MAX_MARKS).map((mark) => <MarkBox key={mark.key} mark={mark} place={place} />)}
    </>
  )
})

function MarkBox({ mark, place }: { mark: Mark; place: Place }) {
  const a = place({ x: mark.box[0], y: mark.box[3] })
  const b = place({ x: mark.box[2], y: mark.box[1] })
  return (
    <rect
      x={a.x - GAP}
      y={a.y - GAP}
      width={Math.max(b.x - a.x, 1) + GAP * 2}
      height={Math.max(b.y - a.y, 1) + GAP * 2}
      rx={2}
      fill={TONES[mark.tone]}
      fillOpacity={mark.dashed ? 0.06 : 0.2}
      stroke={TONES[mark.tone]}
      strokeWidth={1.5}
      strokeDasharray={mark.dashed ? '6 4' : undefined}
    />
  )
}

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
