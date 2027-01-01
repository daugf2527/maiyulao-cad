import { useLayoutEffect, useMemo, useRef } from 'react'
import { overlaps } from '../../../../shared/box.ts'
import type { Matrix } from '../../../../shared/matrix.ts'
import type { Box, Entity } from '../../../../shared/types.ts'
import { sourceWindow } from '../canvas/sourceWindow.ts'
import { matrixOnScreen, sheetToWorld, type Sheet, type View } from '../canvas/view.ts'
import { isLineworkType, outline } from './hitTest.ts'

type Options = {
  entities: Entity[]
  sheet: Sheet
  view: View
  hidden: ReadonlySet<string>
  /** Shows the objects in this place, and not in their own. */
  moveMatrix?: Matrix
  /** Paints over the old picture instead. */
  gone: boolean
}

type PaintedState = { view: View; cssWidth: number; cssHeight: number }

const OVERSCAN = 0.2
const MAX_BACKING_PX = 4096
const REPAINT_DEBOUNCE_MS = 48
const CELL_PX = 4
const FLUSH_VERTICES = 2048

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

function paintSelection(
  canvas: HTMLCanvasElement,
  entities: Entity[],
  sheet: Sheet,
  view: View,
  hidden: ReadonlySet<string>,
  width: number,
  height: number,
  gone: boolean,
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

  const [xmin, , xmax, ymax] = sheet.bbox
  const spanX = Math.abs(xmax - xmin) > 0 ? xmax - xmin : 1
  const spanY = Math.abs(ymax - sheet.bbox[1]) > 0 ? ymax - sheet.bbox[1] : 1
  const sx = sheet.width / spanX
  const sy = sheet.height / spanY
  const ax = sx * k
  const bx = (-xmin * sx - paintedView.x) * k
  const ay = -sy * k
  const by = (ymax * sy - paintedView.y) * k

  ctx.setTransform(scaleDpr, 0, 0, scaleDpr, 0, 0)
  ctx.clearRect(0, 0, cssWidth, cssHeight)
  const styles = getComputedStyle(canvas)
  const color = styles.getPropertyValue(gone ? '--canvas' : '--accent').trim() || (gone ? '#ffffff' : '#f97316')
  ctx.strokeStyle = color
  ctx.fillStyle = color
  ctx.lineCap = 'round'
  ctx.lineJoin = 'round'

  const cols = Math.max(1, Math.ceil(cssWidth / CELL_PX))
  const rows = Math.max(1, Math.ceil(cssHeight / CELL_PX))
  const tinyGrid = new Uint8Array(cols * rows)
  const boxGrid = new Uint8Array(cols * rows)

  ctx.lineWidth = gone ? 4 : 1.75
  ctx.globalAlpha = 1
  ctx.beginPath()
  let verts = 0
  const boxOutlines: [number, number, number, number][] = []
  const flushLines = () => {
    if (verts === 0) return
    ctx.stroke()
    ctx.beginPath()
    verts = 0
  }
  const markTiny = (x: number, y: number) => {
    const cx = Math.floor(x / CELL_PX)
    const cy = Math.floor(y / CELL_PX)
    if (cx < 0 || cy < 0 || cx >= cols || cy >= rows) return
    const idx = cy * cols + cx
    if (tinyGrid[idx] !== 0) return
    tinyGrid[idx] = 1
    ctx.fillRect(x - 0.75, y - 0.75, 1.5, 1.5)
  }

  for (let ei = 0; ei < entities.length; ei += 1) {
    const ent = entities[ei]!
    if (!overlaps(worldBox, ent.bbox)) continue
    for (let pi = 0; pi < ent.parts.length; pi += 1) {
      const part = ent.parts[pi]!
      if (hidden.has(part.layer) || !overlaps(worldBox, part.bbox)) continue
      const x0 = part.bbox[0] * ax + bx
      const x1 = part.bbox[2] * ax + bx
      const y0 = part.bbox[3] * ay + by
      const y1 = part.bbox[1] * ay + by
      const pw = Math.abs(x1 - x0)
      const ph = Math.abs(y1 - y0)
      if (pw <= 3 && ph <= 3) {
        markTiny(0.5 * (x0 + x1), 0.5 * (y0 + y1))
        continue
      }
      const fp = part.flatPoints
      if (fp && fp.length >= 4 && isLineworkType(part.etype)) {
        ctx.moveTo(fp[0]! * ax + bx, fp[1]! * ay + by)
        for (let li = 2; li < fp.length; li += 2) {
          ctx.lineTo(fp[li]! * ax + bx, fp[li + 1]! * ay + by)
        }
        if (part.closed || part.etype === 'CIRCLE') ctx.lineTo(fp[0]! * ax + bx, fp[1]! * ay + by)
        verts += fp.length >> 1
        if (verts >= FLUSH_VERTICES) flushLines()
        continue
      }
      const line = outline(part)
      if (line) {
        const p0 = line[0]!
        ctx.moveTo(p0[0] * ax + bx, p0[1] * ay + by)
        for (let li = 1; li < line.length; li += 1) {
          const p = line[li]!
          ctx.lineTo(p[0] * ax + bx, p[1] * ay + by)
        }
        verts += line.length
        if (verts >= FLUSH_VERTICES) flushLines()
      } else {
        const cx = Math.floor(0.5 * (x0 + x1) / CELL_PX)
        const cy = Math.floor(0.5 * (y0 + y1) / CELL_PX)
        if (pw <= 8 && ph <= 8 && cx >= 0 && cy >= 0 && cx < cols && cy < rows) {
          const idx = cy * cols + cx
          if (boxGrid[idx] !== 0) continue
          boxGrid[idx] = 1
        }
        boxOutlines.push([Math.min(x0, x1), Math.min(y0, y1), pw, ph])
      }
    }
  }
  flushLines()

  if (boxOutlines.length > 0) {
    ctx.lineWidth = gone ? 4 : 1
    ctx.beginPath()
    for (let i = 0; i < boxOutlines.length; i += 1) {
      const [bx0, by0, bw, bh] = boxOutlines[i]!
      ctx.rect(bx0, by0, bw, bh)
    }
    if (gone) {
      ctx.globalAlpha = 0.85
      ctx.fill()
      ctx.globalAlpha = 1
    }
    ctx.stroke()
  }
  return { view: paintedView, cssWidth, cssHeight }
}

/** Keeps a canvas painted with the chosen objects. `onScreen` is where the element around it has to be moved to. */
export function useSelectionCanvas({ entities, sheet, view, hidden, moveMatrix, gone }: Options) {
  const hostRef = useRef<HTMLDivElement>(null)
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const paintedRef = useRef<PaintedState | null>(null)
  const contentKeyRef = useRef<{ entities: Entity[]; sheet: Sheet; hidden: ReadonlySet<string>; gone: boolean } | null>(null)
  /** The view that the last picture was made for. A picture that was only moved to another view is made again at rest. */
  const paintedForRef = useRef<View | null>(null)
  const timerRef = useRef(0)
  const onScreen = useMemo(() => moveMatrix && matrixOnScreen(sheet, view, moveMatrix), [sheet, view, moveMatrix])

  useLayoutEffect(() => {
    const host = hostRef.current
    const canvas = canvasRef.current
    if (!host || !canvas) return
    const width = host.clientWidth
    const height = host.clientHeight
    if (width <= 0 || height <= 0) return

    const prevKey = contentKeyRef.current
    const contentChanged = !prevKey
      || prevKey.entities !== entities
      || prevKey.sheet !== sheet
      || prevKey.hidden !== hidden
      || prevKey.gone !== gone
    contentKeyRef.current = { entities, sheet, hidden, gone }

    // The canvas moves with the objects, so it needs the place that they come from.
    const source = sourceWindow(view, { width, height }, onScreen)
    const runPaint = () => {
      const painted = paintSelection(canvas, entities, sheet, source.view, hidden, source.size.width, source.size.height, gone)
      paintedRef.current = painted
      paintedForRef.current = view
      if (painted) placeCanvas(canvas, painted, view)
    }

    clearTimeout(timerRef.current)
    const painted = paintedRef.current
    if (!contentChanged && painted) placeCanvas(canvas, painted, view)
    if (contentChanged || !painted || !coversView(painted, source.view, source.size.width, source.size.height)) {
      runPaint()
      return
    }
    // Only the objects moved, and the picture has all of them that are on screen.
    if (paintedForRef.current === view) return
    timerRef.current = window.setTimeout(runPaint, REPAINT_DEBOUNCE_MS)
    return () => clearTimeout(timerRef.current)
  }, [entities, sheet, view, onScreen, hidden, gone])

  return { hostRef, canvasRef, onScreen }
}
