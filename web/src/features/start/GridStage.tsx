import { useCallback, useLayoutEffect, useRef, type MouseEvent, type ReactNode } from 'react'
import { Crosshair } from '../../ui/Crosshair'

/** Pixels between thick lines. `.grid-lines` in index.css uses the same number. */
const CELL = 120
/** The light glides in from one corner when the page opens. These are shares of the window. */
const FROM = { x: 1, y: 0.9 }
const REST = { x: 0.27, y: 0.34 }
const GLIDE_MS = 1400

/** A round light that follows the pointer. Its parent decides the shape it shines through. */
export const Light = () => <span data-light className="light" />

/** An empty AutoCAD sheet behind the start card. The grid lights up around the pointer. */
export function GridStage({ children }: { children: ReactNode }) {
  const stageRef = useRef<HTMLElement>(null)
  const gridRef = useRef<HTMLDivElement>(null)
  const litLinesRef = useRef<HTMLSpanElement>(null)
  const snapRef = useRef<HTMLSpanElement>(null)
  const crossRef = useRef<SVGSVGElement>(null)
  const at = useRef({ x: 0, y: 0 })
  const gliding = useRef(0)

  /** Runs on every move, so it skips React and only sets transforms. */
  const light = useCallback((x: number, y: number) => {
    at.current = { x, y }
    const lights = [...(stageRef.current?.querySelectorAll<HTMLElement>('[data-light]') ?? [])]
    // Read every position first. Mixing reads and writes makes the browser lay out the page again each time.
    const boxes = lights.map((spot) => spot.parentElement?.getBoundingClientRect())
    lights.forEach((spot, i) => {
      spot.style.transform = `translate(${x - (boxes[i]?.x ?? 0)}px, ${y - (boxes[i]?.y ?? 0)}px)`
    })
    if (litLinesRef.current) litLinesRef.current.style.transform = `translate(${-x}px, ${-y}px)`
  }, [])

  // The card changes size when the samples arrive or a drawing opens, so its light has to be placed again.
  useLayoutEffect(() => light(at.current.x, at.current.y))

  useLayoutEffect(() => {
    const { innerWidth: width, innerHeight: height } = window
    const still = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    const start = performance.now()
    const step = (now: number) => {
      const left = still ? 0 : (1 - Math.min(1, Math.max(0, now - start) / GLIDE_MS)) ** 4
      light(width * (REST.x + (FROM.x - REST.x) * left), height * (REST.y + (FROM.y - REST.y) * left))
      if (left > 0) gliding.current = requestAnimationFrame(step)
    }
    step(start)
    return () => cancelAnimationFrame(gliding.current)
  }, [light])

  const follow = ({ clientX: x, clientY: y }: MouseEvent) => {
    cancelAnimationFrame(gliding.current)
    light(x, y)
    if (snapRef.current) snapRef.current.style.translate = `${Math.round(x / CELL) * CELL}px ${Math.round(y / CELL) * CELL}px`
    if (crossRef.current) crossRef.current.style.transform = `translate(${Math.round(x)}px, ${Math.round(y)}px)`
  }
  /** The crosshair is only for the empty grid. The card and the buttons keep the normal pointer. */
  const showCursor = (shown: boolean) => {
    const visibility = shown ? 'visible' : 'hidden'
    if (snapRef.current) snapRef.current.style.visibility = visibility
    if (crossRef.current) crossRef.current.style.visibility = visibility
  }

  return (
    <main
      ref={stageRef}
      className="relative grid h-full place-items-center overflow-y-auto bg-canvas p-4"
      onPointerMove={(event) => {
        follow(event)
        showCursor(event.pointerType === 'mouse' && event.target === gridRef.current)
      }}
      onPointerLeave={() => showCursor(false)}
      // While a file is dragged in, the browser sends no pointer moves.
      onDragOver={(event) => {
        follow(event)
        showCursor(false)
      }}
    >
      <div ref={gridRef} className="fixed inset-0 cursor-none overflow-hidden *:pointer-events-none" aria-hidden="true">
        <div className="grid-lines" />
        <span data-light className="light grid-light"><span ref={litLinesRef} className="grid-lines" /></span>
        <span ref={snapRef} className="grid-snap invisible absolute -top-1 -left-1 size-[9px] border border-accent" />
        <Crosshair ref={crossRef} arm={40} canSelect />
        <AxisIcon />
      </div>
      {children}
    </main>
  )
}

/** The X and Y arrows that AutoCAD shows in the corner of a drawing. */
const AxisIcon = () => (
  <svg className="absolute bottom-5 left-5 text-muted max-sm:hidden" width="58" height="58" viewBox="0 0 58 58" fill="none" stroke="currentColor">
    <path d="M6.5 46.5h9v-9h-9zM11 37.5V14M15.5 42H39M8 18l3-5 3 5M35 39l5 3-5 3" />
    <path d="M8.5 1.5 11 5l2.5-3.5M11 5v4M47 38.5l5 7M52 38.5l-5 7" />
  </svg>
)
