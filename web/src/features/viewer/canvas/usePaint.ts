import { useLayoutEffect, useRef } from 'react'
import { around, type Glide } from './glide'
import type { Size, View } from './view'

const HEAVY = 6000
const REST_MS = 140
/** A picture that is shown this much bigger than it was painted starts to look soft. */
const SOFT = 1.35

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
  /** The last glide to another place. */
  way?: Glide
  screen: Size
  hidden: ReadonlySet<string>
}) {
  const { svg, elements, view, way, screen, hidden } = options
  const hostRef = useRef<HTMLDivElement>(null)
  const painted = useRef<View | null>(null)
  const lastWay = useRef<Glide>(undefined)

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
    // A big drawing goes to another place as one picture, so everything on the way must be in it before it starts.
    const starts = way !== lastWay.current
    lastWay.current = way
    if (way && elements >= HEAVY && painted.current) {
      if (view === way.to) {
        paint()
        return
      }
      // Closer by, less is left to pass, so a new picture of only that is sharp again.
      const left = starts ? way.wide : around(view, way.to, screen)
      if (starts || (host.style.willChange && left.k > painted.current.k * SOFT)) {
        show(svg, screen, left)
        host.style.willChange = 'transform'
        painted.current = left
      }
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
  }, [view, way, svg, screen, elements])

  return hostRef
}
