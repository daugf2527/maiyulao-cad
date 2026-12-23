import { memo, useMemo } from 'react'
import type { Entity, Vec } from '../../../../shared/types'
import { shiftOnSheet, transformOf, type Sheet, type View } from '../canvas/view'
import { chunksOf, sameChunk, shapeOf, type Chunk } from './shape'

type Props = {
  entities: Entity[]
  sheet: Sheet
  view: View
  hidden: ReadonlySet<string>
  /** Shows the objects this far from their own place, in drawing units. */
  by?: Vec
  /** `faint` is for objects that are about to leave. `gone` paints over the old picture, which still shows them. */
  look?: 'faint' | 'gone'
}

/** Wide enough to hide the edges of the lines below. */
const COVER = 4

/**
 * Objects in orange, on their own layer. When they follow the pointer only the layer's transform changes,
 * so the browser moves a finished picture and thousands of lines stay smooth.
 */
export const Objects = memo(function Objects({ entities, sheet, view, hidden, by, look }: Props) {
  const chunks = useMemo(() => chunksOf(entities), [entities])
  const color = look === 'gone' ? 'var(--canvas)' : 'var(--accent)'
  const [x, y] = by ? shiftOnSheet(sheet, by) : [0, 0]
  return (
    <svg
      className="pointer-events-none absolute inset-0 size-full overflow-visible"
      style={by && { transform: `translate(${x * view.k}px, ${y * view.k}px)`, willChange: 'transform' }}
      opacity={look === 'faint' ? 0.35 : 1}
      data-objects={look === 'gone' ? 'gone' : by ? 'moved' : 'selected'}
      aria-hidden="true"
    >
      <g transform={transformOf(view)} stroke={color} fill={color}>
        {chunks.map((chunk, i) => <Outlines key={i} chunk={chunk} sheet={sheet} hidden={hidden} gone={look === 'gone'} />)}
      </g>
    </svg>
  )
})

type OutlinesProps = { chunk: Chunk; sheet: Sheet; hidden: ReadonlySet<string>; gone: boolean }

const Outlines = memo(
  function Outlines({ chunk, sheet, hidden, gone }: OutlinesProps) {
    const shape = shapeOf(chunk, sheet, hidden)
    return (
      <>
        <path d={shape.lines} fill="none" strokeWidth={gone ? COVER : 2} strokeLinecap="round" vectorEffect="non-scaling-stroke" />
        <path d={shape.areas} fillOpacity={gone ? 0.85 : 0.14} strokeWidth={1} vectorEffect="non-scaling-stroke" />
      </>
    )
  },
  (a, b) => a.sheet === b.sheet && a.hidden === b.hidden && a.gone === b.gone && sameChunk(a.chunk, b.chunk),
)
