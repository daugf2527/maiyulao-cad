import { memo, useMemo } from 'react'
import type { Entity, Vec } from '../../../../shared/types'
import { shiftOnSheet, transformOf, type Sheet, type View } from '../canvas/view'
import { shapeOf } from './shape'

type Props = {
  entities: Entity[]
  sheet: Sheet
  view: View
  hidden: ReadonlySet<string>
  /** Shows the objects this far from their own place, in drawing units. */
  by?: Vec
  /** For objects that are about to go away. */
  faint?: boolean
}

/**
 * Objects in orange, on their own layer. When they follow the pointer only the layer's transform changes,
 * so the browser moves a finished picture and thousands of lines stay smooth.
 */
export const Objects = memo(function Objects({ entities, sheet, view, hidden, by, faint }: Props) {
  const shape = useMemo(() => shapeOf(entities, sheet, hidden), [entities, sheet, hidden])
  const [x, y] = by ? shiftOnSheet(sheet, by) : [0, 0]
  return (
    <svg
      className="pointer-events-none absolute inset-0 size-full overflow-visible"
      style={by && { transform: `translate(${x * view.k}px, ${y * view.k}px)`, willChange: 'transform' }}
      opacity={faint ? 0.35 : 1}
      data-objects={by ? 'moved' : 'selected'}
      aria-hidden="true"
    >
      <g transform={transformOf(view)} stroke="var(--accent)">
        <path d={shape.lines} fill="none" strokeWidth={2} strokeLinecap="round" vectorEffect="non-scaling-stroke" />
        <path d={shape.areas} fill="var(--accent)" fillOpacity={0.14} strokeWidth={1} vectorEffect="non-scaling-stroke" />
      </g>
    </svg>
  )
})
