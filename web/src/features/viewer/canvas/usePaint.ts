import { useLayoutEffect, useRef } from 'react'
import type { Theme } from '../../../lib/types.ts'
import type { Glide } from './glide.ts'
import { useWorkerCanvas } from './useWorkerCanvas.ts'
import type { Size, View } from './view.ts'

export const HEAVY = 6000
const REST_MS = 140

export const canOffscreenPaint = () => typeof Worker !== 'undefined' && typeof OffscreenCanvas !== 'undefined'

function show(svg: SVGSVGElement, screen: Size, { x, y, k }: View) {
  // A fixed size, so a panel that opens moves the finished picture and does not stretch it.
  svg.setAttribute('width', String(screen.width))
  svg.setAttribute('height', String(screen.height))
  svg.setAttribute('viewBox', `${x} ${y} ${screen.width / k} ${screen.height / k}`)
}

/** Puts the drawing on the page (worker canvas when large, live SVG otherwise) and keeps it in step with view and layers. */
export function usePaint(options: {
  svg: SVGSVGElement | null
  rawSvg?: string | null
  drawBin?: ArrayBuffer | null
  theme: Theme
  showWeights: boolean
  elements: number
  view: View | null
  /** The glide that brought the view here, also after its end. */
  way?: Glide
  screen: Size
  hidden: ReadonlySet<string>
  onWorkerError?: (error: Error) => void
}) {
  const { svg, rawSvg = null, drawBin = null, theme, showWeights, elements, view, way, screen, hidden, onWorkerError } = options
  const workerActive = rawSvg !== null || drawBin !== null
  const hostRef = useRef<HTMLDivElement>(null)
  const painted = useRef<View | null>(null)

  useWorkerCanvas({ hostRef, rawSvg, drawBin, theme, view, screen, hidden, showWeights, onError: onWorkerError })

  useLayoutEffect(() => {
    if (workerActive || !svg) return
    painted.current = null
    const host = hostRef.current
    if (host) {
      host.style.transform = ''
      host.style.willChange = ''
      host.replaceChildren(svg)
    }
  }, [workerActive, svg])

  useLayoutEffect(() => {
    if (workerActive || !svg) return
    for (const group of svg.querySelectorAll<SVGGElement>('g[data-layer]')) {
      group.style.display = hidden.has(group.dataset.layer ?? '') ? 'none' : ''
    }
  }, [workerActive, svg, hidden])

  // Small drawings are redrawn on every move. Big ones are moved as a picture first, then redrawn once it stops.
  useLayoutEffect(() => {
    const host = hostRef.current
    if (workerActive || !svg || !view || !host || screen.width === 0) return
    const paint = () => {
      show(svg, screen, view)
      host.style.transform = ''
      host.style.willChange = ''
      painted.current = view
    }
    if (elements < HEAVY || !painted.current || view === way?.to) {
      paint()
      return
    }
    const next = way?.pictureFor(view, painted.current)
    if (next) {
      show(svg, screen, next)
      painted.current = next
    }
    if (way) host.style.willChange = 'transform'
    const base = painted.current
    const scale = view.k / base.k
    host.style.transform = `translate(${(base.x - view.x) * view.k}px, ${(base.y - view.y) * view.k}px) scale(${scale})`
    // A slow moment on the way is not the end of it.
    if (way) return
    const timer = setTimeout(paint, REST_MS)
    return () => clearTimeout(timer)
  }, [workerActive, view, way, svg, screen, elements])

  return hostRef
}
