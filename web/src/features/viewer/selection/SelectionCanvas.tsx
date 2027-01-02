import { memo } from 'react'
import type { Matrix } from '../../../../shared/matrix'
import type { Entity } from '../../../../shared/types'
import type { Sheet, View } from '../canvas/view'
import { useSelectionCanvas } from './useSelectionCanvas'

type Props = {
  entities: Entity[]
  sheet: Sheet
  view: View
  hidden: ReadonlySet<string>
  moveMatrix?: Matrix
  look?: 'faint' | 'gone'
}

const cssOf = (m: Matrix) => `matrix(${m.join()})`

/** High-density canvas selection overlay supporting 10k+ selected entities at 60 FPS. */
export const SelectionCanvas = memo(function SelectionCanvas({ entities, sheet, view, hidden, moveMatrix, look }: Props) {
  const { hostRef, canvasRef, onScreen } = useSelectionCanvas({ entities, sheet, view, hidden, moveMatrix, gone: look === 'gone' })
  return (
    <div
      ref={hostRef}
      // Nothing is cut off here: this moves with the objects, and its edge would cut off those that come from elsewhere.
      className="pointer-events-none absolute inset-0"
      style={{
        opacity: look === 'faint' ? 0.35 : 1,
        ...(onScreen ? { transform: cssOf(onScreen), transformOrigin: '0 0', willChange: 'transform' } : undefined),
      }}
      data-objects={look === 'gone' ? 'gone' : moveMatrix ? 'moved' : 'selected'}
      aria-hidden="true"
    >
      <canvas ref={canvasRef} className="pointer-events-none absolute top-0 left-0 origin-top-left" style={{ willChange: 'transform' }} />
    </div>
  )
})
