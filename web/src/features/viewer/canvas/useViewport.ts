import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type SetStateAction } from 'react'
import { blankBox } from '../../../../shared/blankSheet.ts'
import { createRafThrottle } from '../../../lib/rafThrottle.ts'
import type { Box, Drawing } from '../../../../shared/types.ts'
import type { Units } from '../../../lib/types.ts'
import { glideTo, type Glide } from './glide.ts'
import { boxToSheet, carryView, fitRect, toScreen, zoomAt, type Sheet, type Size, type View } from './view.ts'

const padding = (screen: Size) => (screen.width < 640 ? 20 : 56)
const WHEEL_SPEED = 0.0022
const PINCH_SPEED = 0.01
/** Zooming and moving in one go counts as one view. */
const REST_MS = 500
const MAX_VIEWS = 10
/** Closer to the edge than this, a place is not well in view. The bars are at the bottom. */
const EDGE = 16
const BARS = 96
/** Points something out, with room around it. */
function viewAround(drawing: Drawing, box: Box, screen: Size, fit: View): View {
  return viewOf(drawing, box, screen, Math.min(screen.width, screen.height) * 0.3, fit.k * 12)
}
function viewOf(drawing: Drawing, box: Box, screen: Size, pad: number, closest: number): View {
  const rect = boxToSheet(drawing, box)
  const k = Math.min(fitRect(rect, screen, pad).k, closest)
  return { k, x: rect.x + rect.width / 2 - screen.width / 2 / k, y: rect.y + rect.height / 2 - screen.height / 2 / k }
}
type Seen = { sheet: Sheet; view: View }

/** Which part of the drawing is on screen, and every way to change it. Mount it again for another sheet. */
export function useViewport(drawing: Drawing, units?: Units) {
  const rootRef = useRef<HTMLDivElement>(null)
  const [screen, setScreen] = useState<Size>({ width: 0, height: 0 })
  /** A glide stays here after its end, until something else moves the view. */
  const [{ view, way }, setNow] = useState<{ view: View | null; way?: Glide }>({ view: null })
  /** Where the view is gliding to. */
  const target = useRef<View | null>(null)
  const frame = useRef(0)
  const stopGlide = useCallback(() => {
    cancelAnimationFrame(frame.current)
    target.current = null
  }, [])
  useEffect(() => () => cancelAnimationFrame(frame.current), [])
  /** How often the person moved the view. Tells the AI when to leave it alone. */
  const moves = useRef(0)
  const jump = useCallback((next: SetStateAction<View | null>) => {
    stopGlide()
    setNow((now) => ({ view: typeof next === 'function' ? next(now.view) : next }))
  }, [stopGlide])
  /** At once, for the hand of the person. It also takes over from a glide. */
  const setView = useCallback((next: SetStateAction<View | null>) => {
    moves.current += 1
    jump(next)
  }, [jump])
  /** Where to go first on a sheet that has no size on the screen yet. */
  const first = useRef<Box | null>(null)
  const shown = useRef<{ drawing: Drawing; fit: View } | null>(null)

  const fitView = useMemo<View | null>(
    () =>
      screen.width > 0
        ? fitRect({ x: 0, y: 0, width: drawing.width, height: drawing.height }, screen, padding(screen))
        : null,
    [drawing, screen],
  )
  /** Always out to a whole empty sheet, because the first objects of a new drawing can be very small. */
  const limits = useMemo<[number, number]>(() => {
    const k = fitView?.k ?? 1
    const blank = screen.width > 0 ? fitRect(boxToSheet(drawing, blankBox(units)), screen, padding(screen)).k : k
    return [Math.min(k, blank) / 5, k * 400]
  }, [fitView, drawing, screen, units])

  useLayoutEffect(() => {
    const root = rootRef.current
    if (!root) return
    const observer = new ResizeObserver(([entry]) => {
      if (entry) setScreen({ width: entry.contentRect.width, height: entry.contentRect.height })
    })
    observer.observe(root)
    return () => observer.disconnect()
  }, [])

  // Fit a newly opened drawing. Once the person has moved it, keep the place when the theme or version changes.
  useLayoutEffect(() => {
    if (!fitView) return
    const last = shown.current
    shown.current = { drawing, fit: fitView }
    // On its way to another place, that place counts.
    const to = target.current
    stopGlide()
    const start = first.current && viewAround(drawing, first.current, screen, fitView)
    first.current = null
    const settle = (now: View | null) => {
      const v = to ?? now
      if (!v || !last) return start ?? fitView
      // Stay fitted when a panel or the theme changes. Another version can have another size, so that one keeps its place.
      if (v === last.fit && String(last.drawing.bbox) === String(drawing.bbox)) return fitView
      return last.drawing === drawing ? v : carryView(last.drawing, drawing, v, screen)
    }
    setNow((now) => ({ view: settle(now.view) }))
  }, [fitView, drawing, screen, stopGlide])

  // React listens to wheel passively, so the page would scroll or zoom too without this.
  useEffect(() => {
    const root = rootRef.current
    if (!root) return
    let pending: { factor: number; at: { x: number; y: number } } | null = null
    const flushWheel = createRafThrottle(() => {
      const next = pending
      pending = null
      if (!next) return
      setView((v) => v && zoomAt(v, next.at, next.factor, limits))
    })
    const onWheel = (event: WheelEvent) => {
      event.preventDefault()
      const rect = root.getBoundingClientRect()
      const at = { x: event.clientX - rect.left, y: event.clientY - rect.top }
      const step = event.deltaMode === WheelEvent.DOM_DELTA_LINE ? event.deltaY * 16 : event.deltaY
      const speed = event.ctrlKey ? PINCH_SPEED : WHEEL_SPEED
      const factor = Math.exp(-Math.max(-160, Math.min(160, step)) * speed)
      pending = { factor: (pending?.factor ?? 1) * factor, at }
      flushWheel.schedule()
    }
    root.addEventListener('wheel', onWheel, { passive: false })
    return () => {
      flushWheel.cancel()
      root.removeEventListener('wheel', onWheel)
    }
  }, [limits, setView])

  // Remembers where the view came to rest, so ZOOM can go back to it.
  const seen = useRef<{ now: Seen | null; before: Seen[] }>({ now: null, before: [] })
  const { bbox, width, height } = drawing
  useEffect(() => {
    if (!view) return
    const timer = setTimeout(() => {
      // The page stood still in the middle of a glide.
      if (target.current) return
      const { now, before } = seen.current
      if (now?.view === view) return
      seen.current = { now: { sheet: { bbox, width, height }, view }, before: now ? [...before, now].slice(-MAX_VIEWS) : before }
    }, REST_MS)
    return () => clearTimeout(timer)
  }, [view, bbox, width, height])
  /** The view, or on the way to another place that place. */
  const heading = () => target.current ?? view
  const previous = () => {
    const { now, before } = seen.current
    const moving = now !== null && now.view !== heading()
    const last = moving ? now : before.at(-1)
    if (!last) return
    const next = { sheet: drawing, view: carryView(last.sheet, drawing, last.view, screen) }
    seen.current = { now: next, before: moving ? before : before.slice(0, -1) }
    glideByHand(next.view)
  }

  /** For a place that the person did not go to by hand, so they see where it is. */
  const glideThere = (to: View) => {
    if (!view || window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      jump(to)
      return
    }
    cancelAnimationFrame(frame.current)
    const next = glideTo(view, to, screen)
    target.current = to
    let start: number | undefined
    const step = (time: number) => {
      start ??= time
      const done = time - start >= next.duration
      setNow({ view: next.at(time - start), way: next })
      if (done) target.current = null
      else frame.current = requestAnimationFrame(step)
    }
    frame.current = requestAnimationFrame(step)
  }

  const glideByHand = (to: View) => {
    moves.current += 1
    glideThere(to)
  }

  const fit = () => fitView && glideByHand(fitView)
  /** Counts from where a glide is going, so a button pressed on the way does not zoom from halfway. */
  const zoom = (factorOf: (from: View) => number) => {
    const from = heading()
    if (from) setView(zoomAt(from, { x: screen.width / 2, y: screen.height / 2 }, factorOf(from), limits))
  }
  const zoomBy = (factor: number) => zoom(() => factor)
  /** 1 is the whole drawing. */
  const zoomTo = (scale: number) => fitView && zoom((from) => (fitView.k * scale) / from.k)
  /** Points something out, with room around it. */
  const focus = (box: Box) => {
    moves.current += 1
    follow(box)
  }
  /** The same for the AI. */
  const follow = (box: Box) => {
    if (fitView) glideThere(viewAround(drawing, box, screen, fitView))
    else first.current = box
  }
  /** How much of the screen a place takes, or null when it is not all in view. On the way to another place, that one counts. */
  const shareOf = (box: Box) => {
    const now = heading()
    if (!now || screen.width === 0) return null
    const rect = boxToSheet(drawing, box)
    const { x, y } = toScreen(now, rect)
    const [width, height] = [rect.width * now.k, rect.height * now.k]
    const isInside = x >= EDGE && y >= EDGE && x + width <= screen.width - EDGE && y + height <= screen.height - BARS
    return isInside ? Math.max(width / screen.width, height / screen.height) : null
  }
  /** Fills the screen with this part, as ZOOM does. */
  const zoomInto = (box: Box) => glideByHand(viewOf(drawing, box, screen, 0, limits[1]))
  const percent = view && fitView ? Math.round((view.k / fitView.k) * 100) : 100

  return { rootRef, screen, view, way, setView, limits, percent, fit, zoomBy, zoomTo, focus, follow, shareOf, zoomInto, previous, moves: () => moves.current }
}
