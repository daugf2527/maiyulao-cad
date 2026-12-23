import { useImperativeHandle, useState, type Ref } from 'react'
import type { Entity, Point } from '../../../../shared/types'
import type { Curve, CurveFinder } from '../../../lib/curves'
import type { Edit } from '../../../lib/types'
import type { Sheet, View } from '../canvas/view'
import { edgePath } from '../points/edgePath'
import type { PointHandle } from '../points/PointInput'
import { ChangePreview } from './ChangePreview'

type Pick = { curve: Curve; at: Point; shift: boolean }
/** What the running command wants to know about a line. */
export type PickRequest = {
  /** Null until the exact lines of the drawing are there. */
  finder: CurveFinder | null
  /** What a click on this line would do. */
  preview: (pick: Pick) => Edit | null
  onPick: (pick: Pick) => void
  /** Nothing usable was there. `changing` is a line that the CLI is still working on. */
  onMiss: (why: 'nothing' | 'changing') => void
}
type Props = PickRequest & { ref: Ref<PointHandle>; sheet: Sheet; view: View; hidden: ReadonlySet<string>; place: (p: Point) => Point }

const NONE: Entity[] = []

/** Asks for one line after another. The line under the pointer lights up, together with what a click would change. */
export function CurvePick({ ref, finder, preview, onPick, onMiss, sheet, view, hidden, place }: Props) {
  const [pointer, setPointer] = useState<{ at: Point; reach: number; shift: boolean } | null>(null)
  // Looked up again here, because the line can be gone after a click without the pointer moving.
  const curve = pointer && finder?.curveAt(pointer.at, pointer.reach)
  const pick = pointer && curve && curve !== 'changing' ? { curve, at: pointer.at, shift: pointer.shift } : null
  const edit = pick && preview(pick)

  useImperativeHandle(ref, () => ({
    move: (at, reach, shift) => {
      setPointer({ at, reach, shift })
      return null
    },
    leave: () => setPointer(null),
    click: (at, reach, shift) => {
      const found = finder?.curveAt(at, reach)
      if (found && found !== 'changing') onPick({ curve: found, at, shift })
      else if (finder) onMiss(found ? 'changing' : 'nothing')
    },
    type: () => false,
  }))

  return (
    <>
      {pick && !edit?.sketch && <PickedCurves curves={[pick.curve]} place={place} />}
      {edit && <ChangePreview edit={edit} entities={NONE} sheet={sheet} view={view} hidden={hidden} place={place} decided={false} />}
    </>
  )
}

export const PickedCurves = ({ curves, place }: { curves: Curve[]; place: (p: Point) => Point }) => (
  <svg className="pointer-events-none absolute inset-0 size-full" data-picked={curves.length} aria-hidden="true">
    {curves.map((curve, i) => <path key={i} d={edgePath(curve.edges, place)} fill="none" stroke="var(--accent)" strokeWidth={2} />)}
  </svg>
)
