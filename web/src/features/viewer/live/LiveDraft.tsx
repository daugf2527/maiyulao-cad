import { memo, useEffect, useEffectEvent, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { createPortal, flushSync } from 'react-dom'
import { MousePointer2Icon } from 'lucide-react'
import { AI_NAMES, type ProgramId } from '../../../../shared/chat'
import type { Box, DimStyle, Point } from '../../../../shared/types'
import type { LiveStep } from '../../../lib/types'
import { toScreen, transformOf, worldToSheet, type Sheet, type View } from '../canvas/view'
import { edgePath } from '../points/edgePath'
import { NewShape } from '../points/NewShapes'
import { boxOfSteps, forward, penAt, stepTime, traceOf, type Progress, type Trace } from './pen'

export type DraftOnSheet = { id: string; steps: LiveStep[]; isDrawing: boolean; isStopped?: boolean; /** The AI program that draws, for the name at the pen. */ program?: ProgramId }
type Props = DraftOnSheet & { /** The objects up to this number are on the page now. */ onSeen: (id: string, last: number) => void; sheet: Sheet; view: View; dimStyles: DimStyle[]; /** Host before `.drawing` so draft hatches sit behind existing lines. */ under?: HTMLElement | null }

/** Between the frame and what is in it, in pixels. */
const GAP = 14
/** How fast the frame grows to its new size. */
const GROW_MS = 110
/** After a pause of the page, the pen does not jump. */
const MAX_FRAME_MS = 100

type Pen = Progress & {
  trace: Trace | null
  tip: Point | null
  box: Box | null
}

/**
 * What the AI drew so far, in our own colour, because it is not in the drawing yet, with its pen and a frame around all of it.
 * The finished shapes are made once, on the sheet, so a move of the view only changes one transform. The pen and the frame
 * change in every frame of the screen, so they skip React and are written straight to the page.
 */
export function LiveDraft({ id, onSeen, steps, isDrawing, isStopped = false, program, sheet, view, dimStyles, under }: Props) {
  const isStill = window.matchMedia('(prefers-reduced-motion: reduce)').matches
  const [count, setCount] = useState(isStill || !isDrawing ? steps.length : 0)
  const pen = useRef<Pen>({ count, share: 0, time: 1, trace: null, tip: null, box: null })
  const lineRef = useRef<SVGPathElement>(null)
  const frameRef = useRef<SVGRectElement>(null)
  const penRef = useRef<HTMLDivElement>(null)
  const shown = useMemo(() => (isStill ? steps : steps.slice(0, count)), [isStill, steps, count])

  const tellSeen = useEffectEvent(() => onSeen(id, shown.at(-1)?.n ?? 0))
  useEffect(() => {
    tellSeen()
  }, [shown])

  /** Puts the pen and the frame where they belong in this view. */
  const place = useEffectEvent(() => {
    const { tip, box } = pen.current
    const onScreen = (p: Point) => toScreen(view, worldToSheet(sheet, p))
    if (tip && penRef.current) {
      const { x, y } = onScreen(tip)
      penRef.current.style.transform = `translate(${x}px, ${y}px)`
      penRef.current.style.visibility = 'visible'
    }
    if (frameRef.current) frameRef.current.style.visibility = box ? 'visible' : 'hidden'
    if (box && frameRef.current) {
      const [a, b] = [onScreen({ x: box[0], y: box[3] }), onScreen({ x: box[2], y: box[1] })]
      const size = { x: a.x - GAP, y: a.y - GAP, width: b.x - a.x + GAP * 2, height: b.y - a.y + GAP * 2 }
      for (const [name, value] of Object.entries(size)) frameRef.current.setAttribute(name, String(value))
    }
  })

  const draw = useEffectEvent((ms: number): boolean => {
    const now = pen.current
    const before = now.count
    // After a stop nothing moves any more, and the person sees at once all that Keep takes. An answer that just ends
    // leaves the pen the few seconds it still needs, or the last script would be there all at once.
    Object.assign(now, isStopped ? { count: steps.length, share: 0 } : forward(now, ms, steps.length))
    if (now.count !== before) now.trace = null
    // At once, or the shape would be gone for a moment between the pen and the page.
    if (now.count !== count) flushSync(() => setCount(now.count))
    const last = steps[now.count - 1]
    const from = last && traceOf(last.shape).end
    const next = steps[now.count]
    now.trace ??= next ? traceOf(next.shape) : null
    const at = now.trace && penAt(now.trace, from ?? now.trace.start, now.share)
    now.tip = at?.tip ?? from ?? now.tip
    lineRef.current?.setAttribute('d', at ? edgePath(at.drawn, (p) => worldToSheet(sheet, p)) : '')
    const goal = boxOfSteps(steps.slice(0, now.count + 1))
    const isSettled = !goal || !now.box || goal.every((value, i) => Math.abs(value - now.box![i]!) * view.k * scaleOf(sheet) < 0.5)
    now.box = !goal || isSettled ? goal : (now.box!.map((value, i) => value + (goal[i]! - value) * (1 - Math.exp(-ms / GROW_MS))) as Box)
    place()
    return now.count < steps.length || !isSettled
  })

  useEffect(() => {
    if (isStill) {
      pen.current.box = boxOfSteps(steps)
      place()
      return
    }
    pen.current.time = stepTime(steps.length - pen.current.count)
    let last: number | undefined
    /** `draw` can run the next effect while it still is in a frame of this one. That frame must not ask for another, or two pens draw. */
    let isGone = false
    let frame = requestAnimationFrame(function next(time) {
      const goesOn = draw(Math.min(MAX_FRAME_MS, time - (last ?? time - 16)))
      last = time
      if (goesOn && !isGone) frame = requestAnimationFrame(next)
    })
    return () => {
      isGone = true
      cancelAnimationFrame(frame)
    }
  }, [steps, isDrawing, isStopped, isStill])
  useLayoutEffect(() => place(), [view, sheet])

  const hatches = useMemo(
    () => shown.filter(({ shape }) => shape.type === 'hatch').map((step) => <DraftShape key={step.n} step={step} sheet={sheet} dimStyles={dimStyles} />),
    [shown, sheet, dimStyles],
  )
  const shapes = useMemo(
    () => shown.filter(({ shape }) => shape.type !== 'hatch').map((step) => <DraftShape key={step.n} step={step} sheet={sheet} dimStyles={dimStyles} />),
    [shown, sheet, dimStyles],
  )
  return (
    <>
      {under && hatches.length > 0 && createPortal(
        <svg className="pointer-events-none absolute inset-0 size-full" aria-hidden="true" data-draft-hatches={hatches.length}>
          <g transform={transformOf(view)} strokeWidth={1.5} fill="none" strokeLinecap="round">
            {hatches}
          </g>
        </svg>,
        under,
      )}
      <svg className="pointer-events-none absolute inset-0 size-full" aria-hidden="true" data-draft={shown.length}>
        <rect ref={frameRef} rx={6} fill="var(--accent)" fillOpacity={0.05} stroke="var(--accent)" strokeOpacity={0.45} />
        <g transform={transformOf(view)} strokeWidth={1.5} fill="none" strokeLinecap="round">
          {!under && hatches}
          {shapes}
          <path ref={lineRef} stroke="var(--accent)" vectorEffect="non-scaling-stroke" />
        </g>
      </svg>
      {!isStill && (
        <div ref={penRef} data-pen className={`pointer-events-none invisible absolute top-0 left-0 size-0 transition-opacity duration-300 ${isDrawing || (!isStopped && count < steps.length) ? '' : 'opacity-0'}`} aria-hidden="true">
          <MousePointer2Icon className="absolute -top-0.5 -left-0.5 size-4 fill-accent text-raised" />
          <span className="absolute top-3.5 left-3 rounded-md bg-accent px-1.5 text-[11px] leading-[18px] font-semibold whitespace-nowrap text-(--on-accent)">{AI_NAMES[program ?? 'claude'].short}</span>
        </div>
      )}
    </>
  )
}

/** Pixels of the sheet for each unit of the drawing. */
const scaleOf = ({ width, bbox }: Sheet) => width / (bbox[2] - bbox[0] || 1)

const DraftShape = memo(function DraftShape({ step, sheet, dimStyles }: { step: LiveStep; sheet: Sheet; dimStyles: DimStyle[] }) {
  const color = step.isRefused ? 'var(--bad)' : 'var(--accent)'
  const place = (p: Point) => worldToSheet(sheet, p)
  const styles = step.newStyle ? [step.newStyle] : dimStyles
  return (
    <g stroke={color} strokeDasharray={step.isRefused ? '5 4' : undefined} opacity={step.isRefused ? 0.7 : undefined}>
      <NewShape shape={step.shape} color={color} place={place} dimStyles={styles} />
    </g>
  )
})
