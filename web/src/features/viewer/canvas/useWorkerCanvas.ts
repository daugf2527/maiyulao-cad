import { useCallback, useEffect, useLayoutEffect, useRef, type RefObject } from 'react'
import type { Theme } from '../../../lib/types.ts'
import type { WorkerIn, WorkerOut } from './canvasWorker.ts'
import type { Size, View } from './view.ts'

const PAINT_DEBOUNCE_MS = 60

type PaintedState = { view: View; cssWidth: number; cssHeight: number }
type PaintJob = { view: View; screen: Size; hidden: string[]; showWeights: boolean }
type LoadJob = { generation: number; svg?: string; buffer?: ArrayBuffer; theme: Theme }

function placeCanvas(canvas: HTMLCanvasElement, painted: PaintedState, view: View) {
  const scale = view.k / painted.view.k
  const tx = (painted.view.x - view.x) * view.k
  const ty = (painted.view.y - view.y) * view.k
  canvas.style.transform = `translate3d(${tx}px, ${ty}px, 0) scale(${scale})`
}

function coversView(painted: PaintedState, view: View, screen: Size): boolean {
  const scale = view.k / painted.view.k
  if (scale < 0.7 || scale > 1.4) return false
  const px0 = painted.view.x
  const py0 = painted.view.y
  const px1 = px0 + painted.cssWidth / painted.view.k
  const py1 = py0 + painted.cssHeight / painted.view.k
  const vx0 = view.x
  const vy0 = view.y
  const vx1 = vx0 + screen.width / view.k
  const vy1 = vy0 + screen.height / view.k
  return px0 <= vx0 && py0 <= vy0 && px1 >= vx1 && py1 >= vy1
}

function postLoad(worker: Worker, job: LoadJob) {
  if (job.buffer) {
    const copy = job.buffer.slice(0)
    worker.postMessage({ type: 'loadBin', generation: job.generation, buffer: copy, theme: job.theme } satisfies WorkerIn, { transfer: [copy] })
  } else if (job.svg) {
    worker.postMessage({ type: 'load', generation: job.generation, svg: job.svg, theme: job.theme } satisfies WorkerIn)
  }
}

/** Off-main-thread `OffscreenCanvas` renderer supporting progressive `DrawBinaryV1` and SVG fallback. */
export function useWorkerCanvas(options: {
  hostRef: RefObject<HTMLDivElement | null>
  rawSvg: string | null
  drawBin: ArrayBuffer | null
  theme: Theme
  view: View | null
  screen: Size
  hidden: ReadonlySet<string>
  showWeights: boolean
  onError?: (error: Error) => void
}) {
  const { hostRef, rawSvg, drawBin, theme, view, screen, hidden, showWeights, onError } = options
  const active = rawSvg !== null || drawBin !== null
  const canvasRef = useRef<HTMLCanvasElement | null>(null)
  const workerRef = useRef<Worker | null>(null)
  const genRef = useRef(0)
  const readyGenRef = useRef(0)
  const erroredGenRef = useRef(0)
  const sentLoadGenRef = useRef(0)
  const seqRef = useRef(0)
  const inFlightRef = useRef(false)
  const pendingLoadRef = useRef<LoadJob | null>(null)
  const pendingRef = useRef<PaintJob | null>(null)
  const timerRef = useRef(0)
  const paintedRef = useRef<PaintedState | null>(null)
  const viewRef = useRef<View | null>(view)
  const onErrorRef = useRef(onError)
  const lastFlagsRef = useRef<{ hidden: ReadonlySet<string>; showWeights: boolean; screen: Size } | null>(null)

  useLayoutEffect(() => {
    onErrorRef.current = onError
  }, [onError])

  const sendJob = useCallback((job: PaintJob) => {
    const worker = workerRef.current
    if (!worker || readyGenRef.current !== genRef.current) {
      pendingRef.current = job
      return
    }
    inFlightRef.current = true
    pendingRef.current = null
    seqRef.current += 1
    const msg: WorkerIn = {
      type: 'paint',
      generation: genRef.current,
      seq: seqRef.current,
      view: job.view,
      screen: job.screen,
      dpr: window.devicePixelRatio || 1,
      hidden: job.hidden,
      showWeights: job.showWeights,
    }
    worker.postMessage(msg)
  }, [])

  useLayoutEffect(() => {
    viewRef.current = view
  }, [view])

  useEffect(() => {
    if (!active) return
    const worker = new Worker(new URL('./canvasWorker.ts', import.meta.url), { type: 'module' })
    workerRef.current = worker
    worker.onmessage = (event: MessageEvent<WorkerOut>) => {
      const msg = event.data
      if (msg.generation !== genRef.current) {
        if (msg.type === 'painted') msg.bitmap.close()
        return
      }
      if (msg.type === 'ready') {
        const wasReady = readyGenRef.current === msg.generation
        readyGenRef.current = msg.generation
        if (pendingRef.current) sendJob(pendingRef.current)
        else if (wasReady && viewRef.current && lastFlagsRef.current) {
          const { screen: sc, hidden: h, showWeights: sw } = lastFlagsRef.current
          if (sc.width > 0 && sc.height > 0) sendJob({ view: viewRef.current, screen: sc, hidden: [...h], showWeights: sw })
        }
        return
      }
      if (msg.type === 'error') {
        inFlightRef.current = false
        if (erroredGenRef.current !== msg.generation) {
          erroredGenRef.current = msg.generation
          onErrorRef.current?.(new Error(msg.message || 'Canvas worker failed'))
        }
        return
      }
      inFlightRef.current = false
      const canvas = canvasRef.current
      if (canvas) {
        if (canvas.width !== msg.bitmap.width) canvas.width = msg.bitmap.width
        if (canvas.height !== msg.bitmap.height) canvas.height = msg.bitmap.height
        const bctx = canvas.getContext('bitmaprenderer')
        if (bctx) {
          bctx.transferFromImageBitmap(msg.bitmap)
        } else {
          const ctx2d = canvas.getContext('2d')
          ctx2d?.clearRect(0, 0, canvas.width, canvas.height)
          ctx2d?.drawImage(msg.bitmap, 0, 0)
          msg.bitmap.close()
        }
        canvas.style.width = `${msg.cssWidth}px`
        canvas.style.height = `${msg.cssHeight}px`
        const painted: PaintedState = { view: msg.paintedView, cssWidth: msg.cssWidth, cssHeight: msg.cssHeight }
        paintedRef.current = painted
        if (viewRef.current) placeCanvas(canvas, painted, viewRef.current)
      } else {
        msg.bitmap.close()
      }
      if (pendingRef.current) sendJob(pendingRef.current)
    }
    const pendingLoad = pendingLoadRef.current
    worker.onerror = (event) => {
      inFlightRef.current = false
      if (erroredGenRef.current !== genRef.current) {
        erroredGenRef.current = genRef.current
        onErrorRef.current?.(new Error(event.message || 'Canvas worker crashed'))
      }
    }
    if (pendingLoad && sentLoadGenRef.current !== pendingLoad.generation) {
      sentLoadGenRef.current = pendingLoad.generation
      postLoad(worker, pendingLoad)
    }
    return () => {
      clearTimeout(timerRef.current)
      worker.terminate()
      workerRef.current = null
      inFlightRef.current = false
      pendingRef.current = null
      sentLoadGenRef.current = 0
    }
  }, [active, sendJob])

  useLayoutEffect(() => {
    const host = hostRef.current
    if (!active || !host) {
      canvasRef.current = null
      paintedRef.current = null
      pendingLoadRef.current = null
      return
    }
    const canvas = document.createElement('canvas')
    canvas.style.position = 'absolute'
    canvas.style.left = '0'
    canvas.style.top = '0'
    canvas.style.transformOrigin = '0 0'
    canvas.style.willChange = 'transform'
    host.style.transform = ''
    host.style.willChange = ''
    host.replaceChildren(canvas)
    canvasRef.current = canvas
    paintedRef.current = null
    lastFlagsRef.current = null
    inFlightRef.current = false
    pendingRef.current = null
    genRef.current += 1
    readyGenRef.current = 0
    const loadJob: LoadJob = drawBin
      ? { generation: genRef.current, buffer: drawBin, theme }
      : { generation: genRef.current, svg: rawSvg ?? undefined, theme }
    pendingLoadRef.current = loadJob
    if (workerRef.current) {
      sentLoadGenRef.current = loadJob.generation
      postLoad(workerRef.current, loadJob)
    }
  }, [hostRef, active, drawBin, rawSvg, theme])

  useLayoutEffect(() => {
    const canvas = canvasRef.current
    if (!active || !canvas || !view || screen.width <= 0 || screen.height <= 0) return
    const prevFlags = lastFlagsRef.current
    const flagsChanged = !prevFlags
      || prevFlags.hidden !== hidden
      || prevFlags.showWeights !== showWeights
      || prevFlags.screen.width !== screen.width
      || prevFlags.screen.height !== screen.height
    lastFlagsRef.current = { hidden, showWeights, screen }

    const painted = paintedRef.current
    if (painted) placeCanvas(canvas, painted, view)

    const job: PaintJob = { view, screen, hidden: [...hidden], showWeights }
    clearTimeout(timerRef.current)
    if (!painted || flagsChanged || !coversView(painted, view, screen)) {
      if (inFlightRef.current || readyGenRef.current !== genRef.current) pendingRef.current = job
      else sendJob(job)
      return
    }
    timerRef.current = window.setTimeout(() => {
      if (inFlightRef.current || readyGenRef.current !== genRef.current) pendingRef.current = job
      else sendJob(job)
    }, PAINT_DEBOUNCE_MS)
  }, [active, view, screen, hidden, showWeights, sendJob])
}
