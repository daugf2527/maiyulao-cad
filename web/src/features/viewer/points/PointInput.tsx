import { useEffect, useImperativeHandle, useMemo, useRef, useState, type Ref } from 'react'
import type { DimStyle, Entity, Point, Shape, SnapGeometry } from '../../../../shared/types'
import { angle, distance, isDistance, readPoint, straighten } from '../../../lib/points'
import { edgeIndexOf } from '../../../lib/edgeIndex'
import { createRafThrottle, type RafThrottle } from '../../../lib/rafThrottle'
import type { Aid, Edit, Units } from '../../../lib/types'
import { worldPerPixel, type Sheet, type View } from '../canvas/view'
import { ChangePreview } from '../selection/ChangePreview'
import { gridStep, toGrid } from './gridStep'
import { Guides } from './Guides'
import { Measurement } from './Measurement'
import { NewShapes } from './NewShapes'
import { Ruler } from './Ruler'
import { SnapMarker } from './SnapMarker'
import { findSnap, type Snap } from './snap'
import { Tag } from './Tag'
import { polarGuide, track, type Guide } from './track'
import { useRested } from './useRested'

/** What the running command wants to know about points. */
export type PointRequest = {
  from: Point | null
  /** What is being typed. It takes the place of the distance beside the pointer. */
  typed: string
  aids: ReadonlySet<Aid>
  /** Polar tracking stops at every multiple of this many degrees. */
  polarStep: number
  /** Empty while object snap is off or not ready. */
  snap: SnapGeometry[]
  /** Objects that are not where the snap points say. */
  gone: ReadonlySet<string>
  /** What the change to these objects would be with one more point. */
  changed?: { preview: (at: Point | null) => Edit | null; entities: Entity[] }
  /** The object that is being drawn, as it would be with one more point. */
  drawn?: { preview: (at: Point | null) => Shape[]; color: string; ruler: boolean }
  /** The point is the opposite corner of a box. Ortho and polar tracking would make the box flat. */
  boxed: boolean
  /** The point is anywhere inside a closed area. Nothing pulls it away, and the area shows when the pointer rests. */
  inside: boolean
  onPoint: (at: Point) => void
}
export type PointHandle = {
  /** Returns the place the crosshair jumps to, or null when it stays under the pointer. */
  move: (at: Point, reach: number, shift: boolean) => Point | null
  leave: () => void
  /** Dragging over lines, for a command that takes many at once. */
  drag?: { over: (at: Point, shift: boolean) => void; end: (shift: boolean, done: boolean) => void }
  click: (at: Point, reach: number, shift: boolean) => void
  /** Reads a typed distance or point. Returns false when it is neither. */
  type: (text: string) => boolean
}

type Props = PointRequest & {
  ref: Ref<PointHandle>
  sheet: Sheet
  view: View
  hidden: ReadonlySet<string>
  units?: Units
  dimStyles: DimStyle[]
  place: (p: Point) => Point
  /** The snap marker is in the way while the drawing itself moves. */
  dragging: boolean
}
type Hover = { at: Point; snap: Snap | null; guides: Guide[]; jumps: boolean }

/** Resting on a snap point for this long remembers it for tracking, as in AutoCAD. */
const REMEMBER_MS = 350
const MAX_REMEMBERED = 7
/** Finding an area takes a moment in a full drawing, so it waits until the pointer rests this long. */
const AREA_MS = 60
const NONE: Point[] = []
const FREE: Pick<PointRequest, 'aids' | 'snap'> = { aids: new Set(), snap: [] }
const same = (a: Point, b: Point) => a.x === b.x && a.y === b.y

/**
 * Asks for one point after another, by clicking or typing. It keeps the pointer's place to itself,
 * so only this small part is drawn again when the pointer moves.
 */
export function PointInput(props: Props) {
  const { ref, from, typed, polarStep, gone, changed, drawn, boxed, inside, onPoint, sheet, view, hidden, units, dimStyles, place, dragging } = props
  const { aids, snap } = inside ? FREE : props
  const [hover, setHover] = useState<Hover | null>(null)
  const [remembered, setRemembered] = useState(NONE)
  const resting = useRef<{ at: Point; timer: number } | null>(null)
  const pendingMoveRef = useRef<{ at: Point; reach: number } | null>(null)
  const lastHoverRef = useRef<Hover | null>(null)
  const moveThrottleRef = useRef<RafThrottle | null>(null)
  const resolveRef = useRef<(at: Point, reach: number) => Hover>(() => ({ at: { x: 0, y: 0 }, snap: null, guides: [], jumps: false }))
  const restRef = useRef<(at: Point | null) => void>(() => {})
  const trackOnRef = useRef(false)

  const rest = (at: Point | null) => {
    if (resting.current && at && same(resting.current.at, at)) return
    if (resting.current) clearTimeout(resting.current.timer)
    resting.current = at && {
      at,
      // Resting on it again forgets it.
      timer: window.setTimeout(
        () => setRemembered((all) => (all.some((p) => same(p, at)) ? all.filter((p) => !same(p, at)) : [...all, at].slice(-MAX_REMEMBERED))),
        REMEMBER_MS,
      ),
    }
  }
  useEffect(() => () => clearTimeout(resting.current?.timer), [])

  /** Object snap comes first, then the guides, and the grid is last. */
  const resolve = (at: Point, reach: number): Hover => {
    const found = snap.length > 0 ? findSnap({ indexes: snap.map(edgeIndexOf), at, reach, leftOut: { hidden, gone }, from: from ?? undefined }) : null
    if (found) return { at: found.at, snap: found, guides: [], jumps: true }
    const onGrid = aids.has('gridSnap')
    const free = onGrid ? toGrid(at, gridStep(worldPerPixel(sheet, view))) : at
    const line = boxed ? null : from
    const straight = aids.has('ortho') && line ? straighten(line, free) : null
    const guides = [
      ...(line && aids.has('polar') && !straight ? [polarGuide(line, at, polarStep)] : []),
      ...(aids.has('track') ? remembered.flatMap((p) => [{ from: p, angle: 0 }, { from: p, angle: Math.PI / 2 }]) : []),
    ]
    const fixed = straight && line ? { from: line, angle: straight.y === line.y ? 0 : Math.PI / 2 } : undefined
    const held = guides.length > 0 ? track(guides, fixed ? free : at, reach, fixed) : null
    if (held && held.guides.length > 0) return { ...held, snap: null, jumps: false }
    return { at: straight ?? free, snap: null, guides: [], jumps: onGrid && !straight }
  }
  const accept = (at: Point) => {
    moveThrottleRef.current?.cancel()
    pendingMoveRef.current = null
    lastHoverRef.current = null
    rest(null)
    setRemembered(NONE)
    onPoint(at)
  }
  useEffect(() => {
    resolveRef.current = resolve
    restRef.current = rest
    trackOnRef.current = aids.has('track')
  })
  useEffect(() => {
    const throttle = createRafThrottle(() => {
      const req = pendingMoveRef.current
      pendingMoveRef.current = null
      if (!req) return
      const next = resolveRef.current(req.at, req.reach)
      lastHoverRef.current = next
      restRef.current(next.snap && trackOnRef.current ? next.snap.at : null)
      setHover(next)
    })
    moveThrottleRef.current = throttle
    return () => {
      throttle.cancel()
      moveThrottleRef.current = null
    }
  }, [])
  useImperativeHandle(ref, () => ({
    move: (at, reach) => {
      pendingMoveRef.current = { at, reach }
      moveThrottleRef.current?.schedule()
      const latest = lastHoverRef.current
      return latest?.jumps ? latest.at : null
    },
    leave: () => {
      moveThrottleRef.current?.cancel()
      pendingMoveRef.current = null
      lastHoverRef.current = null
      rest(null)
      setHover(null)
    },
    click: (at, reach) => {
      moveThrottleRef.current?.cancel()
      pendingMoveRef.current = null
      accept(resolve(at, reach).at)
    },
    type: (text) => {
      // On a single guide, a distance counts from the point that the guide starts at.
      const base = isDistance(text) && hover?.guides.length === 1 ? hover.guides[0]!.from : from
      const point = readPoint(text, base, hover?.at ?? null)
      if (point) accept(point)
      return point !== null
    },
  }))

  const pointer = hover && place(hover.at)
  const measuring = !changed && !drawn
  const edit = changed?.preview(hover?.at ?? null)
  const at = useRested(hover?.at ?? null, inside ? AREA_MS : 0)
  const draw = drawn?.preview
  const shapes = useMemo(() => draw?.(at), [draw, at])
  const counted = from ?? hover?.guides[0]?.from
  return (
    <>
      {changed && edit && (
        <ChangePreview edit={edit} entities={changed.entities} sheet={sheet} view={view} hidden={hidden} place={place} decided={false} />
      )}
      <svg className="pointer-events-none absolute inset-0 size-full" aria-hidden="true">
        <Guides guides={hover?.guides ?? []} remembered={remembered} place={place} />
        {drawn && shapes && <NewShapes shapes={shapes} color={drawn.color} dimStyles={dimStyles} place={place} />}
        {from && hover && measuring ? <Measurement from={from} to={hover.at} units={units} place={place} />
          : from && (!drawn || drawn.ruler) && <Ruler from={place(from)} to={hover && place(hover.at)} dashed={drawn !== undefined} />}
        {pointer && !dragging && (
          <>
            {hover.snap && <SnapMarker kind={hover.snap.kind} at={pointer} />}
            {typed ? (
              <Tag x={pointer.x + 16} y={pointer.y - 34} look="accent">{typed}</Tag>
            ) : (
              counted && (
                <Tag x={pointer.x + 16} y={pointer.y - 34} look="plain">
                  {boxed && from ? sides(from, hover.at) : polar(counted, hover.at)}
                </Tag>
              )
            )}
          </>
        )}
      </svg>
    </>
  )
}

/** Both are in the drawing's own numbers, because those are what can be typed. */
const polar = (from: Point, to: Point) => `${distance(from, to).toFixed(4)} < ${angle(from, to).toFixed(0)}°`
const sides = (from: Point, to: Point) => `${(to.x - from.x).toFixed(4)}, ${(to.y - from.y).toFixed(4)}`
