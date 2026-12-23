import { useState } from 'react'
import type { Aid } from '../../lib/types'

/** The angles that AutoCAD offers. */
export const POLAR_STEPS = [90, 45, 30, 15]

/** Which drawing aids are on. */
export function useAids() {
  const [on, setOn] = useState<ReadonlySet<Aid>>(new Set<Aid>(['polar', 'track', 'snap']))
  const [polarStep, setPolarStep] = useState(POLAR_STEPS[0]!)

  const toggle = (aid: Aid) =>
    setOn((now) => {
      const next = new Set(now)
      if (!next.delete(aid)) next.add(aid)
      // Ortho and polar tracking both decide the direction, so AutoCAD only allows one of them.
      if (next.has(aid) && (aid === 'ortho' || aid === 'polar')) next.delete(aid === 'ortho' ? 'polar' : 'ortho')
      return next
    })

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
