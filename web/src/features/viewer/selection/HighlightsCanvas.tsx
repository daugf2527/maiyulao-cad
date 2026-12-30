import { memo, useLayoutEffect, useRef } from 'react'
import { overlaps } from '../../../../shared/box'
import type { Box, Vec } from '../../../../shared/types'
import { sheetToWorld, type Sheet, type View } from '../canvas/view'
import type { Mark, Tone } from './focus'
import type { RoomPolygon } from '../../../lib/types'

type Props = {
  marks: readonly Mark[]
  room: RoomPolygon[] | null
  sheet: Sheet
  view: View
}

type PaintedState = { view: View; cssWidth: number; cssHeight: number }
type MarkBucket = { tone: Tone; dashed: boolean; rects: number[] }

const OVERSCAN = 0.2
const MAX_BACKING_PX = 4096
const REPAINT_DEBOUNCE_MS = 48
const CELL_PX = 4
const SMALL_MARK_PX = 6
const GAP = 3

const TONE_VARS: Record<Tone, [string, string]> = {
  accent: ['--accent', '#f97316'],
  warn: ['--warn', '#eab308'],
  added: ['--good', '#22c55e'],
  removed: ['--bad', '#ef4444'],
}

function placeCanvas(canvas: HTMLCanvasElement, painted: PaintedState, view: View) {
  const scale = view.k / painted.view.k
  const tx = (painted.view.x - view.x) * view.k
  const ty = (painted.view.y - view.y) * view.k
  canvas.style.transform = `translate3d(${tx}px, ${ty}px, 0) scale(${scale})`
}

function coversView(painted: PaintedState, view: View, width: number, height: number): boolean {
  const scale = view.k / painted.view.k
  if (scale < 0.72 || scale > 1.38) return false
  const px0 = painted.view.x
  const py0 = painted.view.y
  const px1 = px0 + painted.cssWidth / painted.view.k
  const py1 = py0 + painted.cssHeight / painted.view.k
  return px0 <= view.x && py0 <= view.y && px1 >= view.x + width / view.k && py1 >= view.y + height / view.k
}

function paintHighlights(
  canvas: HTMLCanvasElement,
  marks: readonly Mark[],
  room: RoomPolygon[] | null,
  sheet: Sheet,
  view: View,
  width: number,
  height: number,
): PaintedState | null {
  const padX = Math.round(width * OVERSCAN)
  const padY = Math.round(height * OVERSCAN)
  const cssWidth = width + padX * 2
  const cssHeight = height + padY * 2
  const rawDpr = Math.max(1, Math.min(2, window.devicePixelRatio || 1))
  const scaleDpr = Math.min(rawDpr, MAX_BACKING_PX / cssWidth, MAX_BACKING_PX / cssHeight)
  const pxW = Math.max(1, Math.round(cssWidth * scaleDpr))
  const pxH = Math.max(1, Math.round(cssHeight * scaleDpr))
  if (canvas.width !== pxW) canvas.width = pxW
  if (canvas.height !== pxH) canvas.height = pxH
  canvas.style.width = `${cssWidth}px`
  canvas.style.height = `${cssHeight}px`

  const ctx = canvas.getContext('2d')
  if (!ctx) return null
  const k = view.k
  const paintedView: View = { k, x: view.x - padX / k, y: view.y - padY / k }
  const tl = sheetToWorld(sheet, { x: paintedView.x, y: paintedView.y })
  const br = sheetToWorld(sheet, { x: paintedView.x + cssWidth / k, y: paintedView.y + cssHeight / k })
  const worldBox: Box = [Math.min(tl.x, br.x), Math.min(tl.y, br.y), Math.max(tl.x, br.x), Math.max(tl.y, br.y)]

  const [xmin, ymin, xmax, ymax] = sheet.bbox
  const sx = sheet.width / (Math.abs(xmax - xmin) > 0 ? xmax - xmin : 1)
  const sy = sheet.height / (Math.abs(ymax - ymin) > 0 ? ymax - ymin : 1)
  const ax = sx * k
  const bx = (-xmin * sx - paintedView.x) * k
  const ay = -sy * k
  const by = (ymax * sy - paintedView.y) * k

  ctx.setTransform(scaleDpr, 0, 0, scaleDpr, 0, 0)
  ctx.clearRect(0, 0, cssWidth, cssHeight)
  const styles = getComputedStyle(canvas)
  const resolveTone = (tone: Tone) => styles.getPropertyValue(TONE_VARS[tone][0]).trim() || TONE_VARS[tone][1]

  if (room?.some((polygon) => polygon.points.length >= 3)) {
    const accent = resolveTone('accent')
    ctx.beginPath()
    const drawRing = (ring: Vec[]) => {
      if (ring.length < 3) return
      ctx.moveTo(ring[0]![0] * ax + bx, ring[0]![1] * ay + by)
      for (let i = 1; i < ring.length; i += 1) {
        ctx.lineTo(ring[i]![0] * ax + bx, ring[i]![1] * ay + by)
      }
      ctx.closePath()
    }
    for (const polygon of room) {
      drawRing(polygon.points)
      for (const hole of polygon.holes) drawRing(hole)
    }
    ctx.fillStyle = accent
    ctx.globalAlpha = 0.28
    ctx.fill('evenodd')
    ctx.strokeStyle = accent
    ctx.globalAlpha = 1
    ctx.lineWidth = 2
    ctx.lineJoin = 'round'
    ctx.setLineDash([])
    ctx.stroke()
  }

  const cols = Math.max(1, Math.ceil(cssWidth / CELL_PX))
  const rows = Math.max(1, Math.ceil(cssHeight / CELL_PX))
  const seenGrid = new Map<string, Uint8Array>()
  const buckets = new Map<string, MarkBucket>()

  for (let i = 0; i < marks.length; i += 1) {
    const m = marks[i]!
    if (!overlaps(worldBox, m.box)) continue
    const x0 = m.box[0] * ax + bx
    const x1 = m.box[2] * ax + bx
    const y0 = m.box[3] * ay + by
    const y1 = m.box[1] * ay + by
    const rw = Math.max(Math.abs(x1 - x0), 1) + GAP * 2
    const rh = Math.max(Math.abs(y1 - y0), 1) + GAP * 2
    const rx = Math.min(x0, x1) - GAP
    const ry = Math.min(y0, y1) - GAP
    const dashed = m.dashed === true
    const key = `${m.tone}${dashed ? '-d' : ''}`
    if (Math.abs(x1 - x0) <= SMALL_MARK_PX && Math.abs(y1 - y0) <= SMALL_MARK_PX) {
      let grid = seenGrid.get(key)
      if (!grid) {
        grid = new Uint8Array(cols * rows)
        seenGrid.set(key, grid)
      }
      const cx = Math.floor((rx + rw * 0.5) / CELL_PX)
      const cy = Math.floor((ry + rh * 0.5) / CELL_PX)
      if (cx >= 0 && cy >= 0 && cx < cols && cy < rows) {
        const cell = cy * cols + cx
        if (grid[cell] !== 0) continue
        grid[cell] = 1
      }
    }
    let bucket = buckets.get(key)
    if (!bucket) {
      bucket = { tone: m.tone, dashed, rects: [] }
      buckets.set(key, bucket)
    }
    bucket.rects.push(rx, ry, rw, rh)
  }

  for (const bucket of buckets.values()) {
    const color = resolveTone(bucket.tone)
    ctx.beginPath()
    for (let i = 0; i < bucket.rects.length; i += 4) {
      ctx.rect(bucket.rects[i]!, bucket.rects[i + 1]!, bucket.rects[i + 2]!, bucket.rects[i + 3]!)
    }
    ctx.fillStyle = color
    ctx.globalAlpha = bucket.dashed ? 0.06 : 0.2
    ctx.fill()
    ctx.strokeStyle = color
    ctx.globalAlpha = 1
    ctx.lineWidth = 1.5
    ctx.lineJoin = 'round'
    ctx.setLineDash(bucket.dashed ? [6, 4] : [])
    ctx.stroke()
  }
  ctx.setLineDash([])
  return { view: paintedView, cssWidth, cssHeight }
}

/** High-density canvas highlight overlay for block instances, rooms, check issues, and diffs. */
export const HighlightsCanvas = memo(function HighlightsCanvas({ marks, room, sheet, view }: Props) {
  const hostRef = useRef<HTMLDivElement>(null)
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const paintedRef = useRef<PaintedState | null>(null)
  const contentKeyRef = useRef<{ marks: readonly Mark[]; room: RoomPolygon[] | null; sheet: Sheet } | null>(null)
  const timerRef = useRef(0)

  useLayoutEffect(() => {
    const host = hostRef.current
    const canvas = canvasRef.current
    if (!host || !canvas) return
    const width = host.clientWidth
    const height = host.clientHeight
    if (width <= 0 || height <= 0) return

    const prevKey = contentKeyRef.current
    const contentChanged = !prevKey || prevKey.marks !== marks || prevKey.room !== room || prevKey.sheet !== sheet
    contentKeyRef.current = { marks, room, sheet }

    const runPaint = () => {
      const painted = paintHighlights(canvas, marks, room, sheet, view, width, height)
      paintedRef.current = painted
      if (painted) placeCanvas(canvas, painted, view)
    }

    clearTimeout(timerRef.current)
    const painted = paintedRef.current
    if (!contentChanged && painted) placeCanvas(canvas, painted, view)
    if (contentChanged || !painted || !coversView(painted, view, width, height)) {
      runPaint()
      return
    }
    timerRef.current = window.setTimeout(runPaint, REPAINT_DEBOUNCE_MS)
    return () => clearTimeout(timerRef.current)
  }, [marks, room, sheet, view])

  return (
    <div ref={hostRef} className="pointer-events-none absolute inset-0 overflow-hidden" data-highlights="canvas" aria-hidden="true">
      <canvas ref={canvasRef} className="pointer-events-none absolute top-0 left-0 origin-top-left" style={{ willChange: 'transform' }} />
    </div>
  )
})
