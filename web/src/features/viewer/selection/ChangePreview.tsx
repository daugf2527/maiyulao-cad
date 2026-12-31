import { useMemo } from 'react'
import { leaves, placesOf } from '../../../../shared/matrix'
import type { Entity, Point } from '../../../../shared/types'
import type { Edit } from '../../../lib/types'
import type { Sheet, View } from '../canvas/view'
import { edgePath } from '../points/edgePath'
import { Objects } from './Objects'

type Props = {
  edit: Edit
  /** The selected objects, when the change is about those. */
  entities: Entity[]
  sheet: Sheet
  view: View
  hidden: ReadonlySet<string>
  place: (p: Point) => Point
  /** True once it was clicked. What it takes away is then painted over, because the old picture still shows it. */
  decided: boolean
}

/** What a change does, before the CLI's own picture shows it. */
export function ChangePreview({ edit: { action, sketch }, entities, sheet, view, hidden, place, decided }: Props) {
  const places = useMemo(() => placesOf(action), [action])
  const same = { entities, sheet, view, hidden }
  return (
    <>
      {decided && entities.length > 0 && leaves(action) && action.op !== 'join' && <Objects {...same} look="gone" />}
      {places.length > 0 && <Objects {...same} places={places} />}
      {sketch && (
        <svg className="pointer-events-none absolute inset-0 size-full" data-sketch={decided ? 'decided' : 'asked'} aria-hidden="true">
          <g fill="none" strokeLinejoin="round">
            <path d={edgePath(sketch.gone, place)} stroke="var(--canvas)" strokeWidth={4} />
            {!decided && <path d={edgePath(sketch.gone, place)} stroke="var(--accent)" strokeWidth={1.5} strokeDasharray="4 4" />}
            <path d={edgePath(sketch.shown, place)} stroke="var(--accent)" strokeWidth={2} />
          </g>
        </svg>
      )}
    </>
  )
}
