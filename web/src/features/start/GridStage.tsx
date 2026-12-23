import { useRef, type MouseEvent, type PointerEvent, type ReactNode } from 'react'
import { Crosshair } from '../../ui/Crosshair'

/** Pixels between thick lines. `.grid-lines` in index.css uses the same number. */
const CELL = 120

/** An empty AutoCAD sheet behind the start card. The grid lights up around the pointer. */
export function GridStage({ children }: { children: ReactNode }) {
  const gridRef = useRef<HTMLDivElement>(null)
  const snapRef = useRef<HTMLSpanElement>(null)
  const crossRef = useRef<SVGSVGElement>(null)

  /** Runs on every move, so it skips React and writes straight to the page. */
  const moveLight = (event: MouseEvent<HTMLElement>) => {
    const { clientX: x, clientY: y, currentTarget: stage } = event
    stage.dataset.live = ''
    stage.style.setProperty('--light-x', `${x}px`)
    stage.style.setProperty('--light-y', `${y}px`)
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
      className="grid-stage relative grid h-full place-items-center overflow-y-auto bg-canvas p-4"
      onPointerMove={(event: PointerEvent<HTMLElement>) => {
        moveLight(event)
        showCursor(event.pointerType === 'mouse' && event.target === gridRef.current)
      }}
      onPointerLeave={() => showCursor(false)}
      // While a file is dragged in, the browser sends no pointer moves.
      onDragOver={(event) => {
        moveLight(event)
        showCursor(false)
      }}
    >
      <div ref={gridRef} className="fixed inset-0 cursor-none overflow-hidden" aria-hidden="true">
        <div className="grid-lines pointer-events-none absolute inset-0" />
        <div className="grid-light grid-lines pointer-events-none absolute top-0 left-0" />
        <span ref={snapRef} className="grid-snap pointer-events-none invisible absolute -top-1 -left-1 size-[9px] border border-accent" />
        <Crosshair ref={crossRef} arm={20} canSelect />
        <AxisIcon />
      </div>
      {children}
    </main>
  )
}

/** The X and Y arrows that AutoCAD shows in the corner of a drawing. */
const AxisIcon = () => (
  <svg className="pointer-events-none absolute bottom-5 left-5 text-muted max-sm:hidden" width="58" height="58" viewBox="0 0 58 58" fill="none" stroke="currentColor">
    <path d="M6.5 46.5h9v-9h-9zM11 37.5V14M15.5 42H39M8 18l3-5 3 5M35 39l5 3-5 3" />
    <path d="M8.5 1.5 11 5l2.5-3.5M11 5v4M47 38.5l5 7M52 38.5l-5 7" />
  </svg>
)
