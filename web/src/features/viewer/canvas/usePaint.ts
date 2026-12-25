import { useLayoutEffect, useRef } from 'react'
import type { Glide } from './glide'
import type { Size, View } from './view'

const HEAVY = 6000
const REST_MS = 140

function show(svg: SVGSVGElement, screen: Size, { x, y, k }: View) {
  // A fixed size, so a panel that opens moves the finished picture and does not stretch it.
  svg.setAttribute('width', String(screen.width))
  svg.setAttribute('height', String(screen.height))
  svg.setAttribute('viewBox', `${x} ${y} ${screen.width / k} ${screen.height / k}`)
}

/** Puts the drawing's SVG on the page and keeps it in step with the view and the hidden layers. */
export function usePaint(options: {
  svg: SVGSVGElement
  elements: number
  view: View | null
  /** The glide that brought the view here, also after its end. */
  way?: Glide
  screen: Size
  hidden: ReadonlySet<string>
}) {
  const { svg, elements, view, way, screen, hidden } = options
  const hostRef = useRef<HTMLDivElement>(null)
  const painted = useRef<View | null>(null)

  useLayoutEffect(() => {
    painted.current = null
    hostRef.current?.replaceChildren(svg)
  }, [svg])

  useLayoutEffect(() => {
    for (const group of svg.querySelectorAll<SVGGElement>('g[data-layer]')) {
      group.style.display = hidden.has(group.dataset.layer ?? '') ? 'none' : ''
    }
  }, [svg, hidden])

  // Small drawings are redrawn on every move. Big ones are moved as a picture first, then redrawn once it stops.
  useLayoutEffect(() => {
    const host = hostRef.current
    if (!view || !host || screen.width === 0) return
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
  }, [view, way, svg, screen, elements])

  return hostRef
}
