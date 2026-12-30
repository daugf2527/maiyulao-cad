import { memo, useId, useMemo } from 'react'
import type { Matrix } from '../../../../shared/matrix'
import { boxOfAll } from '../../../../shared/box'
import type { Entity } from '../../../../shared/types'
import { canOffscreenPaint } from '../canvas/usePaint'
import { boxToSheet, matrixOnScreen, matrixOnSheet, transformOf, type Sheet, type View } from '../canvas/view'
import { SelectionCanvas } from './SelectionCanvas'
import { chunksOf, copiesFor, sameChunk, shapeOf, type Chunk } from './shape'

type Props = {
  entities: Entity[]
  sheet: Sheet
  view: View
  hidden: ReadonlySet<string>
  /** Shows the objects in these places, and not in their own. */
  places?: Matrix[]
  /** `faint` is for objects that are about to leave. `gone` paints over the old picture, which still shows them. */
  look?: 'faint' | 'gone'
}

/** Wide enough to hide the edges of the lines below. */
const COVER = 4
const CANVAS_THRESHOLD = 250
const cssOf = (matrix: Matrix) => `matrix(${matrix.join()})`
const keepsSize = ([a, b, c, d]: Matrix) => Math.abs(Math.abs(a * d - b * c) - 1) < 1e-9

/**
 * Objects in orange, on their own layer. Large selections (>= 250 objects) render on a 2D canvas
 * with viewport culling and GPU transform dragging so 16k+ objects pan/zoom at 60 FPS.
 */
export const Objects = memo(function Objects({ entities, sheet, view, hidden, places, look }: Props) {
  const id = useId()
  const slides = places?.length === 1 && keepsSize(places[0]!)
  const copies = places && !slides ? places : null
  const useCanvas = !copies && entities.length >= CANVAS_THRESHOLD && canOffscreenPaint()
  const chunks = useMemo(() => (useCanvas ? [] : chunksOf(entities)), [entities, useCanvas])
  if (useCanvas) {
    return (
      <SelectionCanvas
        entities={entities}
        sheet={sheet}
        view={view}
        hidden={hidden}
        moveMatrix={slides ? places![0] : undefined}
        look={look}
      />
    )
  }
  const color = look === 'gone' ? 'var(--canvas)' : 'var(--accent)'
  const outlines = chunks.map((chunk, i) => <Outlines key={i} chunk={chunk} sheet={sheet} hidden={hidden} gone={look === 'gone'} />)
  return (
    <svg
      className="pointer-events-none absolute inset-0 size-full overflow-visible"
      style={slides ? { transform: cssOf(matrixOnScreen(sheet, view, places[0]!)), transformOrigin: '0 0', willChange: 'transform' } : undefined}
      opacity={look === 'faint' ? 0.35 : 1}
      data-objects={look === 'gone' ? 'gone' : places ? 'moved' : 'selected'}
      aria-hidden="true"
    >
      {copies && <defs><g id={id}>{outlines}</g></defs>}
      <g transform={transformOf(view)} stroke={color} fill={color}>
        {copies ? <Copies href={`#${id}`} entities={entities} sheet={sheet} places={copies} /> : outlines}
      </g>
    </svg>
  )
})

/** The same objects in many places. The browser keeps one picture of them. Very many are only shown as boxes. */
function Copies({ href, entities, sheet, places }: { href: string; entities: Entity[]; sheet: Sheet; places: Matrix[] }) {
  const { full, boxes } = useMemo(() => copiesFor(entities), [entities])
  const box = useMemo(() => boxToSheet(sheet, boxOfAll(entities.map((entity) => entity.bbox))), [entities, sheet])
  return places.slice(0, full + boxes).map((place, i) => {
    const transform = cssOf(matrixOnSheet(sheet, place))
    return i < full
      ? <use key={i} href={href} transform={transform} />
      : <rect key={i} {...box} transform={transform} fill="none" vectorEffect="non-scaling-stroke" />
  })
}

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
