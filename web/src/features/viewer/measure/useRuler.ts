import { useMemo, useState } from 'react'
import type { Point, SnapGeometry } from '../../../../shared/types'
import { findSnap, indexSnap, type Snap } from './snap'

type Options = { active: boolean; snapGeometry?: SnapGeometry; hidden: ReadonlySet<string> }

/** The measuring tool: two clicks, each one pulled to an exact point when there is one near. */
export function useRuler({ active, snapGeometry, hidden }: Options) {
  const [points, setPoints] = useState<Point[]>([])
  const [hover, setHover] = useState<{ at: Point; snap: Snap | null } | null>(null)
  const index = useMemo(() => snapGeometry && indexSnap(snapGeometry), [snapGeometry])
  const [wasActive, setWasActive] = useState(active)
  // Leaving the tool drops a half-finished measurement.
  if (active !== wasActive) {
    setWasActive(active)
    setPoints([])
    setHover(null)
  }
  const waiting = points.length === 1

  const resolve = (at: Point, reach: number) => {
    const snap = index ? findSnap({ index, at, reach, hidden, from: waiting ? points[0] : undefined }) : null
    return { at: snap?.at ?? at, snap }
  }
  return {
    points: waiting && hover ? [points[0]!, hover.at] : points,
    snap: hover?.snap ?? null,
    move: (at: Point, reach: number) => setHover(resolve(at, reach)),
    click: (at: Point, reach: number) => {
      const next = resolve(at, reach).at
      setPoints(waiting ? [points[0]!, next] : [next])
    },
    leave: () => setHover(null),
  }
}
