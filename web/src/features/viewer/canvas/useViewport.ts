import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import type { Box, Drawing } from '../../../../shared/types'
import { boxToSheet, carryView, fitRect, zoomAt, type Size, type View } from './view'

const padding = (screen: Size) => (screen.width < 640 ? 20 : 56)
const WHEEL_SPEED = 0.0022
const PINCH_SPEED = 0.01

/** Which part of the drawing is on screen, and every way to change it. Mount it again for another sheet. */
export function useViewport(drawing: Drawing) {
  const rootRef = useRef<HTMLDivElement>(null)
  const [screen, setScreen] = useState<Size>({ width: 0, height: 0 })
  const [view, setView] = useState<View | null>(null)
  const shown = useRef<{ drawing: Drawing; fit: View } | null>(null)

  const fitView = useMemo<View | null>(
    () =>
      screen.width > 0
        ? fitRect({ x: 0, y: 0, width: drawing.width, height: drawing.height }, screen, padding(screen))
        : null,
    [drawing, screen],
  )
  const limits = useMemo<[number, number]>(() => [(fitView?.k ?? 1) / 5, (fitView?.k ?? 1) * 400], [fitView])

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
    setView((v) => {
      if (!v || !last) return fitView
      // Stay fitted when a panel or the theme changes. Another version can have another size, so that one keeps its place.
      if (v === last.fit && String(last.drawing.bbox) === String(drawing.bbox)) return fitView
      return last.drawing === drawing ? v : carryView(last.drawing, drawing, v, screen)
    })
  }, [fitView, drawing, screen])

  // React listens to wheel passively, so the page would scroll or zoom too without this.
  useEffect(() => {
    const root = rootRef.current
    if (!root) return
    const onWheel = (event: WheelEvent) => {
      event.preventDefault()
      const rect = root.getBoundingClientRect()
      const at = { x: event.clientX - rect.left, y: event.clientY - rect.top }
      const step = event.deltaMode === WheelEvent.DOM_DELTA_LINE ? event.deltaY * 16 : event.deltaY
      const speed = event.ctrlKey ? PINCH_SPEED : WHEEL_SPEED
      const factor = Math.exp(-Math.max(-160, Math.min(160, step)) * speed)
      setView((v) => v && zoomAt(v, at, factor, limits))
    }
    root.addEventListener('wheel', onWheel, { passive: false })
    return () => root.removeEventListener('wheel', onWheel)
  }, [limits])

  const fit = () => fitView && setView(fitView)
  const zoomBy = (factor: number) =>
    setView((v) => v && zoomAt(v, { x: screen.width / 2, y: screen.height / 2 }, factor, limits))
  const focus = (box: Box) => {
    const rect = boxToSheet(drawing, box)
    const target = fitRect(rect, screen, Math.min(screen.width, screen.height) * 0.3)
    const k = Math.min(target.k, (fitView?.k ?? 1) * 12)
    setView({
      k,
      x: rect.x + rect.width / 2 - screen.width / 2 / k,
      y: rect.y + rect.height / 2 - screen.height / 2 / k,
    })
  }
  const percent = view && fitView ? Math.round((view.k / fitView.k) * 100) : 100

  return { rootRef, screen, view, setView, limits, percent, fit, zoomBy, focus }
}
