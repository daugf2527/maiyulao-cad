import { useLayoutEffect, useRef } from 'react'
import type { Size, View } from './view'

const HEAVY = 6000
const REST_MS = 140

/** Puts the drawing's SVG on the page and keeps it in step with the view and the hidden layers. */
export function usePaint(options: {
  svg: SVGSVGElement
  elements: number
  view: View | null
  screen: Size
  hidden: ReadonlySet<string>
}) {
  const { svg, elements, view, screen, hidden } = options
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
      // A fixed size, so a panel that opens moves the finished picture and does not stretch it.
      svg.setAttribute('width', String(screen.width))
      svg.setAttribute('height', String(screen.height))
      svg.setAttribute('viewBox', `${view.x} ${view.y} ${screen.width / view.k} ${screen.height / view.k}`)
      host.style.transform = ''
      painted.current = view
    }
    const base = painted.current
    if (elements < HEAVY || !base) {
      paint()
      return
    }
    const scale = view.k / base.k
    host.style.transform = `translate(${(base.x - view.x) * view.k}px, ${(base.y - view.y) * view.k}px) scale(${scale})`
    const timer = setTimeout(paint, REST_MS)
    return () => clearTimeout(timer)
  }, [view, svg, screen, elements])

  return hostRef
}
