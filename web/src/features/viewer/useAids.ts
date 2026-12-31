import { useMemo, useState } from 'react'
import type { Aid } from '../../lib/types'

/** The angles that AutoCAD offers. */
export const POLAR_STEPS = [90, 45, 30, 15]

/** On from the start, as in a new AutoCAD drawing. Snap to grid stays off, because it would pull every point away from the pointer. */
const FIRST: readonly Aid[] = ['grid', 'polar', 'track', 'snap']

/** Which drawing aids are on. The drawing itself says whether it shows line weights, until someone chooses. */
export function useAids(showWeights: boolean) {
  const [chosen, setOn] = useState<ReadonlySet<Aid>>(() => new Set(FIRST))
  const [weights, setWeights] = useState<boolean | null>(null)
  const on = useMemo(() => ((weights ?? showWeights) ? new Set<Aid>([...chosen, 'lineWeights']) : chosen), [chosen, weights, showWeights])
  const [polarStep, setPolarStep] = useState(POLAR_STEPS[0]!)

  const toggle = (aid: Aid) => {
    if (aid === 'lineWeights') {
      setWeights(!on.has(aid))
      return
    }
    setOn((now) => {
      const next = new Set(now)
      if (!next.delete(aid)) next.add(aid)
      // Ortho and polar tracking both decide the direction, so AutoCAD only allows one of them.
      if (next.has(aid) && (aid === 'ortho' || aid === 'polar')) next.delete(aid === 'ortho' ? 'polar' : 'ortho')
      return next
    })
  }

  return {
    on,
    polarStep,
    toggle,
    /** Someone who picks an angle wants to use it. */
    setPolarStep: (step: number) => {
      setPolarStep(step)
      if (!on.has('polar')) toggle('polar')
    },
  }
}
export type Aids = ReturnType<typeof useAids>
