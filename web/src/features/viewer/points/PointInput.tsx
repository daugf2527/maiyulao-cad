import { useImperativeHandle, useState, type Ref } from 'react'
import type { Entity, Point, SnapGeometry } from '../../../../shared/types'
import { useI18n } from '../../../i18n/useI18n'
import { angle, distance, readPoint, straighten } from '../../../lib/points'
import type { Units } from '../../../lib/types'
import type { Sheet, View } from '../canvas/view'
import { Objects } from '../selection/Objects'
import { Ruler } from './Ruler'
import { SnapMarker } from './SnapMarker'
import { findSnap, snapIndexOf, type Snap } from './snap'
import { Tag } from './Tag'

/** What the running command wants to know about points. */
export type PointRequest = {
  from: Point | null
  /** The second point, once it is there. */
  to: Point | null
  /** What is being typed. It takes the place of the distance beside the pointer. */
  typed: string
  ortho: boolean
  /** Leave out to work without object snap. */
  snap?: SnapGeometry
  /** These objects follow the pointer once there is a first point. */
  carried?: Entity[]
  onPoint: (at: Point) => void
}
export type PointHandle = {
  move: (at: Point, reach: number) => void
  leave: () => void
  click: (at: Point, reach: number) => void
  /** Reads a typed distance or point. Returns false when it is neither. */
  type: (text: string) => boolean
}

type Props = PointRequest & {
  ref: Ref<PointHandle>
  sheet: Sheet
  view: View
  hidden: ReadonlySet<string>
  units?: Units
  place: (p: Point) => Point
  /** The snap marker is in the way while the drawing itself moves. */
  dragging: boolean
}

/**
 * Asks for one point after another, by clicking or typing. It keeps the pointer's place to itself,
 * so only this small part is drawn again when the pointer moves.
 */
export function PointInput(props: Props) {
  const { ref, from, to, typed, ortho, snap, carried, onPoint, sheet, view, hidden, units, place, dragging } = props
  const { fmt } = useI18n()
  const [hover, setHover] = useState<{ at: Point; snap: Snap | null } | null>(null)
  /** The point to count from. A finished measurement starts again with the next click. */
  const start = to ? null : from

  const resolve = (at: Point, reach: number) => {
    const found = snap ? findSnap({ index: snapIndexOf(snap), at, reach, hidden, from: start ?? undefined }) : null
    return { at: found?.at ?? (ortho && start ? straighten(start, at) : at), snap: found }
  }
  useImperativeHandle(ref, () => ({
    move: (at, reach) => setHover(resolve(at, reach)),
    leave: () => setHover(null),
    click: (at, reach) => onPoint(resolve(at, reach).at),
    type: (text) => {
      const point = readPoint(text, start, hover?.at ?? null)
      if (point) onPoint(point)
      return point !== null
    },
  }))

  const end = to ?? (start && hover ? hover.at : null)
  const pointer = hover && place(hover.at)
  const middle = from && end && { x: (place(from).x + place(end).x) / 2, y: (place(from).y + place(end).y) / 2 }
  return (
    <>
      {carried && start && hover && (
        <Objects entities={carried} sheet={sheet} view={view} hidden={hidden} by={[hover.at.x - start.x, hover.at.y - start.y]} />
      )}
      <svg className="pointer-events-none absolute inset-0 size-full" aria-hidden="true">
        {from && <Ruler from={place(from)} to={end && place(end)} />}
        {middle && !carried && (
          <Tag x={middle.x} y={middle.y - 28} look="accent" centred>{fmt.length(distance(from, end), units)}</Tag>
        )}
        {pointer && !dragging && (
          <>
            {hover.snap && <SnapMarker kind={hover.snap.kind} at={pointer} />}
            {typed ? (
              <Tag x={pointer.x + 16} y={pointer.y - 34} look="accent">{typed}</Tag>
            ) : (
              start && <Tag x={pointer.x + 16} y={pointer.y - 34} look="plain">{polar(start, hover.at)}</Tag>
            )}
          </>
        )}
      </svg>
    </>
  )
}

/** The distance in the drawing's own numbers, because that is what can be typed, and the angle. */
const polar = (from: Point, to: Point) => `${distance(from, to).toFixed(4)} < ${angle(from, to).toFixed(0)}°`
