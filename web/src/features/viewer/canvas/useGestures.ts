import { useEffect, useRef, useState, type Dispatch, type PointerEvent, type SetStateAction } from 'react'
import type { Box, Point } from '../../../../shared/types.ts'
import { createRafThrottle, type RafThrottle } from '../../../lib/rafThrottle.ts'
import { pinchView, type View } from './view.ts'

const CLICK_SLOP = 4
export const DOUBLE_CLICK_MS = 400
const WHEEL_BUTTON = 1
const RIGHT_BUTTON = 2

type Options = {
  /** True when dragging draws a selection box instead of moving the drawing. */
  selects: boolean
  /** True when dragging draws a line over what to change. */
  strokes: boolean
  limits: [number, number]
  setView: Dispatch<SetStateAction<View | null>>
  toWorld: (at: Point) => Point | null
  onFit: () => void
  onMove: (at: Point, world: Point | null, press: Press) => void
  onClick: (world: Point, press: Press) => void
  onWindow: (box: Box, crossing: boolean, press: Press) => void
  onStroke: (world: Point, press: Press) => void
  /** `done` is false when the browser took the pointer away. */
  onStrokeEnd: (press: Press, done: boolean) => void
  /** Updates the rubber-band box directly without triggering React state updates on pointer moves. */
  onArea?: (area: Area | null) => void
}
export type Press = { touch: boolean; shift: boolean }
const pressOf = (event: PointerEvent): Press => ({ touch: event.pointerType === 'touch', shift: event.shiftKey })
export type Area = { from: Point; to: Point }

const pointOf = (event: PointerEvent): Point => {
  const rect = event.currentTarget.getBoundingClientRect()
  return { x: event.clientX - rect.left, y: event.clientY - rect.top }
}

/** Two fingers by their pointer ids, so places taken at different times belong to the same fingers. */
type Fingers = { ids: [number, number]; at: [Point, Point] }

/**
 * The two fingers that zoom: the first two down. A third one changes nothing. The places are copied, so what
 * was taken stays as it was however the pointers are kept afterwards.
 */
function fingersOf(pointers: ReadonlyMap<number, Point>): Fingers | null {
  const [a, b] = pointers.entries()
  return a && b ? { ids: [a[0], b[0]], at: [{ ...a[1] }, { ...b[1] }] } : null
}

const samePlace = (a: Point, b: Point) => a.x === b.x && a.y === b.y

/** Turns mouse, pen and finger input into moving, zooming, clicking and box selection. */
export function useGestures(options: Options) {
  const { selects, strokes, limits, setView, toWorld, onFit, onMove, onClick, onWindow, onArea } = options
  const [dragging, setDragging] = useState(false)
  const areaRef = useRef<Area | null>(null)
  const setBox = (next: Area | null) => {
    areaRef.current = next
    onArea?.(next)
  }
  const pointers = useRef(new Map<number, Point>())
  const press = useRef<{ start: Point; moved: boolean; selecting: boolean; stroking: boolean } | null>(null)
  /** True for a box that was started with a click. It follows the pointer until the next click. */
  const stretching = useRef(false)
  const lastWheelClick = useRef(0)
  const setViewRef = useRef(setView)
  const limitsRef = useRef(limits)
  const panDeltaRef = useRef({ dx: 0, dy: 0 })
  /** Where the two fingers were when the view last followed them. Both can move, also more than once, before it does again. */
  const pinchFromRef = useRef<Fingers | null>(null)
  const viewThrottleRef = useRef<RafThrottle | null>(null)
  useEffect(() => {
    setViewRef.current = setView
    limitsRef.current = limits
  }, [setView, limits])
  useEffect(() => {
    const throttle = createRafThrottle(() => {
      const from = pinchFromRef.current
      pinchFromRef.current = null
      const [a, b] = from ? from.ids.map((id) => pointers.current.get(id)) : []
      const panNext = panDeltaRef.current
      if (panNext.dx !== 0 || panNext.dy !== 0) {
        const { dx, dy } = panNext
        panDeltaRef.current = { dx: 0, dy: 0 }
        setViewRef.current((v) => v && { ...v, x: v.x - dx / v.k, y: v.y - dy / v.k })
      }
      // Compared by where they are, not by which objects hold them: fingers that are back where they were ask for nothing.
      if (from && a && b && !(samePlace(a, from.at[0]) && samePlace(b, from.at[1]))) {
        setViewRef.current((v) => v && pinchView(v, from.at, [a, b], limitsRef.current))
      }
    })
    viewThrottleRef.current = throttle
    return () => {
      throttle.cancel()
      viewThrottleRef.current = null
    }
  }, [])

  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button === RIGHT_BUTTON) return
    if (event.button === WHEEL_BUTTON) {
      const again = event.timeStamp - lastWheelClick.current < DOUBLE_CLICK_MS
      lastWheelClick.current = again ? 0 : event.timeStamp
      if (again) {
        // Not a press to drag with, or a hand that shakes a little would stop it.
        onFit()
        return
      }
    }
    event.currentTarget.setPointerCapture(event.pointerId)
    const at = pointOf(event)
    pointers.current.set(event.pointerId, at)
    // One finger always moves the drawing.
    const draws = event.button === 0 && event.pointerType !== 'touch'
    press.current = { start: at, moved: pointers.current.size > 1, selecting: selects && draws, stroking: strokes && draws }
  }

  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const at = pointOf(event)
    const world = toWorld(at)
    onMove(at, world, pressOf(event))
    const last = pointers.current.get(event.pointerId)
    if (!last || !press.current) {
      if (stretching.current && world && areaRef.current) setBox({ ...areaRef.current, to: world })
      return
    }
    const fingers = fingersOf(pointers.current)
    if (fingers) {
      pinchFromRef.current ??= fingers
      pointers.current.set(event.pointerId, at)
      viewThrottleRef.current?.schedule()
      return
    }
    const { start, moved, selecting, stroking } = press.current
    if (!moved && Math.hypot(at.x - start.x, at.y - start.y) < CLICK_SLOP) return
    press.current.moved = true
    if (stroking) {
      const from = moved ? null : toWorld(start)
      if (from) options.onStroke(from, pressOf(event))
      if (world) options.onStroke(world, pressOf(event))
      return
    }
    if (selecting) {
      const from = toWorld(start)
      if (from && world) setBox({ from: areaRef.current?.from ?? from, to: world })
      return
    }
    setDragging(true)
    pointers.current.set(event.pointerId, at)
    panDeltaRef.current.dx += at.x - last.x
    panDeltaRef.current.dy += at.y - last.y
    viewThrottleRef.current?.schedule()
  }

  const onPointerUp = (event: PointerEvent<HTMLDivElement>) => {
    viewThrottleRef.current?.flush()
    const released = event.type === 'pointerup'
    const clicked = released && press.current?.moved === false && event.button === 0
    const boxed = released && press.current?.selecting === true && (press.current.moved || stretching.current)
    const stroked = press.current?.stroking === true && press.current.moved
    const start = press.current?.start
    const how = pressOf(event)
    pointers.current.delete(event.pointerId)
    if (pointers.current.size > 0) return
    press.current = null
    setDragging(false)
    if (stroked) {
      options.onStrokeEnd(how, released)
      return
    }
    // Moving the drawing with the wheel button does not end a box that was started with a click.
    if (stretching.current && !boxed) return
    stretching.current = false
    const from = areaRef.current?.from ?? (start && toWorld(start))
    setBox(null)
    const to = toWorld(pointOf(event))
    // A quick drag can end before its box was drawn, so the end comes from this event and not from the box.
    if (boxed && from && to) {
      onWindow([Math.min(from.x, to.x), Math.min(from.y, to.y), Math.max(from.x, to.x), Math.max(from.y, to.y)], to.x < from.x, how)
    } else if (clicked && to) onClick(to, how)
  }

  return {
    dragging,
    areaRef,
    /** Starts a selection box here, as AutoCAD does after a click on an empty place. */
    startArea: (from: Point, to: Point) => {
      stretching.current = true
      setBox({ from, to })
    },
    /** Returns true when there was a box to put away. */
    dropArea: () => {
      const open = areaRef.current !== null
      stretching.current = false
      setBox(null)
      return open
    },
    handlers: { onPointerDown, onPointerMove, onPointerUp, onPointerCancel: onPointerUp },
  }
}
