import { useEffect, useImperativeHandle, useRef, useState, type Ref } from 'react'
import type { Entity, Point } from '../../../../shared/types'
import type { Curve, CurveFinder } from '../../../lib/curves'
import { createRafThrottle, type RafThrottle } from '../../../lib/rafThrottle'
import type { Edit } from '../../../lib/types'
import type { Sheet, View } from '../canvas/view'
import { edgePath } from '../points/edgePath'
import type { PointHandle } from '../points/PointInput'
import { ChangePreview } from './ChangePreview'

type Crossed = { curve: Curve; at: Point }
type Pick = Crossed & { shift: boolean }
/** What the running command wants to know about a line. */
export type PickRequest = {
  /** Null until the exact lines of the drawing are there. */
  finder: CurveFinder | null
  /** What a click on this line would do. */
  preview: (pick: Pick) => Edit | null
  onPick: (pick: Pick) => void
  /** Nothing usable was there. `changing` is a line that the CLI is still working on. */
  onMiss: (why: 'nothing' | 'changing') => void
  /** Takes every line that was dragged over. Left out when the command takes one line at a time. */
  fence: { preview: (crossed: Crossed[], shift: boolean) => Edit | null; onCross: (crossed: Crossed[], shift: boolean) => void } | null
}
type Props = PickRequest & { ref: Ref<PointHandle>; sheet: Sheet; view: View; hidden: ReadonlySet<string>; place: (p: Point) => Point }

const NONE: Entity[] = []

/** Asks for one line after another. The line under the pointer lights up, together with what a click would change. */
export function CurvePick({ ref, finder, preview, onPick, onMiss, fence, sheet, view, hidden, place }: Props) {
  const [pointer, setPointer] = useState<{ at: Point; reach: number; shift: boolean } | null>(null)
  const [stroke, setStroke] = useState<{ points: Point[]; crossed: Crossed[]; shift: boolean } | null>(null)
  const pendingMoveRef = useRef<{ at: Point; reach: number; shift: boolean } | null>(null)
  const strokeRef = useRef<{ points: Point[]; crossed: Crossed[]; shift: boolean } | null>(null)
  const moveThrottleRef = useRef<RafThrottle | null>(null)
  const strokeThrottleRef = useRef<RafThrottle | null>(null)
  useEffect(() => {
    const moveThrottle = createRafThrottle(() => {
      const next = pendingMoveRef.current
      pendingMoveRef.current = null
      if (next) setPointer(next)
    })
    const strokeThrottle = createRafThrottle(() => {
      const cur = strokeRef.current
      setStroke(cur ? { points: cur.points.slice(), crossed: cur.crossed.slice(), shift: cur.shift } : null)
    })
    moveThrottleRef.current = moveThrottle
    strokeThrottleRef.current = strokeThrottle
    return () => {
      moveThrottle.cancel()
      strokeThrottle.cancel()
      moveThrottleRef.current = null
      strokeThrottleRef.current = null
    }
  }, [])
  const cut = stroke && stroke.crossed.length > 0 ? fence?.preview(stroke.crossed, stroke.shift) : null
  // Looked up again here, because the line can be gone after a click without the pointer moving.
  const curve = pointer && finder?.curveAt(pointer.at, pointer.reach)
  const pick = !stroke && pointer && curve && curve !== 'changing' ? { curve, at: pointer.at, shift: pointer.shift } : null
  const edit = pick && preview(pick)

  useImperativeHandle(ref, () => ({
    move: (at, reach, shift) => {
      pendingMoveRef.current = { at, reach, shift }
      moveThrottleRef.current?.schedule()
      return null
    },
    leave: () => {
      moveThrottleRef.current?.cancel()
      pendingMoveRef.current = null
      setPointer(null)
    },
    click: (at, reach, shift) => {
      const found = finder?.curveAt(at, reach)
      if (found && found !== 'changing') onPick({ curve: found, at, shift })
      else if (finder) onMiss(found ? 'changing' : 'nothing')
    },
    type: () => false,
    drag: fence
      ? {
          over: (at, shift) => {
            let cur = strokeRef.current
            if (!cur) {
              cur = { points: [], crossed: [], shift }
              strokeRef.current = cur
            }
            const last = cur.points.at(-1)
            cur.points.push(at)
            if (last && finder) {
              const hits = finder.crossedBy(last, at)
              for (let i = 0; i < hits.length; i += 1) cur.crossed.push(hits[i]!)
            }
            cur.shift = shift
            strokeThrottleRef.current?.schedule()
          },
          end: (shift, done) => {
            strokeThrottleRef.current?.cancel()
            const final = strokeRef.current
            strokeRef.current = null
            if (done && final && final.crossed.length > 0) fence.onCross(final.crossed, shift)
            setStroke(null)
          },
        }
      : undefined,
  }))

  return (
    <>
      {pick && !edit?.sketch && <PickedCurves curves={[pick.curve]} place={place} />}
      {cut && <ChangePreview edit={cut} entities={NONE} sheet={sheet} view={view} hidden={hidden} place={place} decided={false} />}
      {stroke && (
        <svg className="pointer-events-none absolute inset-0 size-full" data-stroke={stroke.crossed.length} aria-hidden="true">
          <polyline points={stroke.points.map((p) => `${place(p).x},${place(p).y}`).join(' ')} fill="none" stroke="var(--muted)" strokeDasharray="3 3" />
        </svg>
      )}
      {edit && <ChangePreview edit={edit} entities={NONE} sheet={sheet} view={view} hidden={hidden} place={place} decided={false} />}
    </>
  )
}

export const PickedCurves = ({ curves, place }: { curves: Curve[]; place: (p: Point) => Point }) => (
  <svg className="pointer-events-none absolute inset-0 size-full" data-picked={curves.length} aria-hidden="true">
    {curves.map((curve, i) => <path key={i} d={edgePath(curve.edges, place)} fill="none" stroke="var(--accent)" strokeWidth={2} />)}
  </svg>
)
