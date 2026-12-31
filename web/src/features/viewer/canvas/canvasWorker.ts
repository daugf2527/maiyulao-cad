import Flatbush from 'flatbush'
import { compileSvgClips, paintSvgFallback, type CompiledSvgClip, type CompiledSvgCmd, type FrameInfo } from './canvasSvgPaint.ts'
import { compileBatchPath, decodeDrawBinary, type BinBatch, type BinClip, type BinStyle, type BinText } from './drawBinary.ts'
import { parseSvgDisplayList } from './svgDisplayList.ts'
import type { Theme } from '../../../lib/types.ts'
import type { Size, View } from './view.ts'

export type WorkerIn =
  | { type: 'loadBin'; generation: number; buffer: ArrayBuffer; theme: Theme }
  | { type: 'load'; generation: number; svg: string; theme: Theme }
  | { type: 'paint'; generation: number; seq: number; view: View; screen: Size; dpr: number; hidden: string[]; showWeights: boolean }

export type WorkerOut =
  | { type: 'ready'; generation: number }
  | { type: 'error'; generation: number; message: string }
  | { type: 'painted'; generation: number; seq: number; bitmap: ImageBitmap; paintedView: View; cssWidth: number; cssHeight: number }

type CompiledBinClip = { path: Path2D; rule: 'evenodd' | 'nonzero'; parent: number }
type BinState = {
  rtcX: number
  rtcY: number
  layers: string[]
  clips: CompiledBinClip[]
  styles: BinStyle[]
  batches: BinBatch[]
  batchPaths: (Path2D | null)[]
  texts: BinText[]
  tree: Flatbush | null
  compileCursor: number
}

const MAX_BACKING_PX = 4096
const OVERSCAN = 0.25
const FIRST_SLICE_BATCHES = 400
const SLICE_BUDGET_MS = 24
const FONT_FAMILY = "'Noto Sans CJK SC', 'PingFang SC', 'Microsoft YaHei', sans-serif"

let currentGen = 0
let mode: 'none' | 'bin' | 'svg' = 'none'
let binScene: BinState | null = null
let svgClipMap = new Map<string, CompiledSvgClip>()
let svgItems: CompiledSvgCmd[] = []
let sliceTimer = 0
const canvas = new OffscreenCanvas(1, 1)
const ctx = canvas.getContext('2d')

function compileBinClips(specs: BinClip[]): CompiledBinClip[] {
  return specs.map((spec) => {
    const path = new Path2D()
    for (const r of spec.rings) {
      if (r.length < 6) continue
      path.moveTo(r[0]!, r[1]!)
      for (let i = 2; i < r.length; i += 2) path.lineTo(r[i]!, r[i + 1]!)
      path.closePath()
    }
    return { path, rule: spec.rule, parent: spec.parentIdx }
  })
}

function binClipChain(clips: CompiledBinClip[], idx: number): CompiledBinClip[] {
  const chain: CompiledBinClip[] = []
  let cur = idx
  let guard = 0
  while (cur >= 0 && cur < clips.length && guard < 16) {
    const entry = clips[cur]!
    chain.push(entry)
    cur = entry.parent
    guard += 1
  }
  chain.reverse()
  return chain
}

function stepBinCompile(gen: number, initial: boolean) {
  if (gen !== currentGen || !binScene) return
  const s = binScene
  try {
    const deadline = performance.now() + SLICE_BUDGET_MS
    const limit = initial ? Math.min(s.batches.length, FIRST_SLICE_BATCHES) : s.batches.length
    while (s.compileCursor < limit) {
      const i = s.compileCursor
      const b = s.batches[i]!
      s.batchPaths[i] = compileBatchPath(b.subpaths, b.coords)
      s.compileCursor += 1
      if (!initial && (s.compileCursor & 31) === 0 && performance.now() >= deadline) break
    }
    if (initial || s.compileCursor >= s.batches.length) {
      self.postMessage({ type: 'ready', generation: gen } satisfies WorkerOut)
    }
    if (s.compileCursor < s.batches.length) {
      sliceTimer = setTimeout(() => stepBinCompile(gen, false), 0) as unknown as number
    }
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err)
    console.error('[canvasWorker]', err)
    binScene = null
    mode = 'none'
    self.postMessage({ type: 'error', generation: gen, message } satisfies WorkerOut)
  }
}

function beginFrame(msg: Extract<WorkerIn, { type: 'paint' }>): FrameInfo {
  const padX = Math.round(msg.screen.width * OVERSCAN)
  const padY = Math.round(msg.screen.height * OVERSCAN)
  const cssWidth = msg.screen.width + padX * 2
  const cssHeight = msg.screen.height + padY * 2
  const rawDpr = Math.max(1, Math.min(2, msg.dpr || 1))
  const scaleDpr = Math.min(rawDpr, MAX_BACKING_PX / cssWidth, MAX_BACKING_PX / cssHeight)
  const pxW = Math.max(1, Math.round(cssWidth * scaleDpr))
  const pxH = Math.max(1, Math.round(cssHeight * scaleDpr))
  if (canvas.width !== pxW) canvas.width = pxW
  if (canvas.height !== pxH) canvas.height = pxH
  const k = msg.view.k
  const paintedView: View = { k, x: msg.view.x - padX / k, y: msg.view.y - padY / k }
  return {
    cssWidth, cssHeight, pxW, pxH, k, effScale: k * scaleDpr, paintedView,
    vx0: paintedView.x, vy0: paintedView.y, vx1: paintedView.x + cssWidth / k, vy1: paintedView.y + cssHeight / k,
  }
}

function drawBinScene(msg: Extract<WorkerIn, { type: 'paint' }>, s: BinState) {
  if (!ctx) return
  const f = beginFrame(msg)
  const hidden = new Set(msg.hidden)
  const minSpan = 0.35 / f.k
  ctx.setTransform(1, 0, 0, 1, 0, 0)
  ctx.clearRect(0, 0, f.pxW, f.pxH)
  ctx.setTransform(f.effScale, 0, 0, f.effScale, (s.rtcX - f.vx0) * f.effScale, (s.rtcY - f.vy0) * f.effScale)

  const hits = s.tree ? s.tree.search(f.vx0 - s.rtcX, f.vy0 - s.rtcY, f.vx1 - s.rtcX, f.vy1 - s.rtcY) : []
  const nb = s.batches.length
  hits.sort((a, b) => {
    const oa = a < nb ? s.batches[a]!.orderSeq : s.texts[a - nb]!.orderSeq
    const ob = b < nb ? s.batches[b]!.orderSeq : s.texts[b - nb]!.orderSeq
    return oa !== ob ? oa - ob : a - b
  })

  let activeClip = -1
  let lastFont = ''
  const switchClip = (next: number) => {
    if (next === activeClip) return
    if (activeClip >= 0) ctx.restore()
    activeClip = next
    if (next >= 0) {
      ctx.save()
      lastFont = ''
      for (const c of binClipChain(s.clips, next)) ctx.clip(c.path, c.rule)
    }
  }
  for (let hi = 0; hi < hits.length; hi += 1) {
    const id = hits[hi]!
    if (id < nb) {
      const p = s.batchPaths[id]
      if (!p) continue
      const b = s.batches[id]!
      if (hidden.has(s.layers[b.layerIdx] ?? '0')) continue
      const st = s.styles[b.styleIdx]
      if (!st) continue
      if (!st.fill && b.x1 - b.x0 < minSpan && b.y1 - b.y0 < minSpan) continue
      switchClip(b.clipIdx)
      if (st.fill) { ctx.globalAlpha = st.fillAlpha; ctx.fillStyle = st.fill; ctx.fill(p, st.fillRule) }
      if (st.stroke && st.strokeWidth > 0) {
        ctx.globalAlpha = st.strokeAlpha
        ctx.strokeStyle = st.stroke
        ctx.lineCap = st.buttCap ? 'butt' : 'round'
        ctx.lineJoin = st.buttCap ? 'miter' : 'round'
        const baseW = !msg.showWeights && st.isWeight ? 1 : st.strokeWidth
        ctx.lineWidth = st.nonScaling ? baseW / f.k : baseW
        ctx.setLineDash(st.dash ? (st.nonScaling ? st.dash.map((v) => v / f.k) : st.dash) : [])
        ctx.stroke(p)
      }
    } else {
      const t = s.texts[id - nb]!
      if (t.fontSize * f.k < 1.8 || hidden.has(s.layers[t.layerIdx] ?? '0')) continue
      switchClip(t.clipIdx)
      ctx.globalAlpha = t.alpha
      ctx.fillStyle = t.color
      const nextFont = `${t.fontSize}px ${FONT_FAMILY}`
      if (nextFont !== lastFont) { ctx.font = nextFont; lastFont = nextFont }
      ctx.textAlign = t.align
      ctx.textBaseline = 'alphabetic'
      const rotated = Math.abs(t.rotDeg) > 0.5
      if (rotated) {
        ctx.save()
        ctx.translate(t.rotCx, t.rotCy)
        ctx.rotate((t.rotDeg * Math.PI) / 180)
        ctx.translate(-t.rotCx, -t.rotCy)
      }
      if (t.textLength > 0) ctx.fillText(t.text, t.x, t.y, t.textLength)
      else ctx.fillText(t.text, t.x, t.y)
      if (t.underline && t.textLength > 0) {
        const sx = t.align === 'right' ? t.x - t.textLength : t.align === 'center' ? t.x - t.textLength / 2 : t.x
        ctx.fillRect(sx, t.y + t.fontSize * 0.12, t.textLength, Math.max(t.fontSize * 0.06, 0.5 / f.k))
      }
      if (rotated) ctx.restore()
    }
  }
  switchClip(-1)
  ctx.globalAlpha = 1
  const bitmap = canvas.transferToImageBitmap()
  self.postMessage({ type: 'painted', generation: msg.generation, seq: msg.seq, bitmap, paintedView: f.paintedView, cssWidth: f.cssWidth, cssHeight: f.cssHeight } satisfies WorkerOut, { transfer: [bitmap] })
}

self.onmessage = (event: MessageEvent<WorkerIn>) => {
  const msg = event.data
  if (msg.type === 'loadBin') {
    clearTimeout(sliceTimer); currentGen = msg.generation; mode = 'bin'
    try {
      const d = decodeDrawBinary(msg.buffer, msg.theme)
      const total = d.batches.length + d.texts.length
      const tree = total > 0 ? new Flatbush(total, 16, Float32Array) : null
      for (const b of d.batches) tree!.add(b.x0, b.y0, b.x1, b.y1)
      for (const t of d.texts) tree!.add(t.x0, t.y0, t.x1, t.y1)
      tree?.finish()
      binScene = { rtcX: d.rtcX, rtcY: d.rtcY, layers: d.layers, clips: compileBinClips(d.clips), styles: d.styles, batches: d.batches, batchPaths: new Array(d.batches.length).fill(null), texts: d.texts, tree, compileCursor: 0 }
      svgItems = []; svgClipMap = new Map()
      stepBinCompile(msg.generation, true)
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err)
      console.error('[canvasWorker]', err)
      binScene = null
      mode = 'none'
      self.postMessage({ type: 'error', generation: msg.generation, message } satisfies WorkerOut)
    }
    return
  }
  if (msg.type === 'load') {
    clearTimeout(sliceTimer); currentGen = msg.generation; mode = 'svg'; binScene = null
    try {
      const parsed = parseSvgDisplayList(msg.svg, msg.theme)
      svgClipMap = compileSvgClips(parsed.clips)
      svgItems = parsed.items.map((it): CompiledSvgCmd => {
        if (it.kind === 'path') return { ...it, path2d: new Path2D(it.d) }
        if (it.kind === 'circle') { const p = new Path2D(); p.arc(it.cx, it.cy, it.r, 0, Math.PI * 2); return { ...it, path2d: p } }
        return it
      })
      self.postMessage({ type: 'ready', generation: msg.generation } satisfies WorkerOut)
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err)
      console.error('[canvasWorker]', err)
      svgClipMap = new Map()
      svgItems = []
      mode = 'none'
      self.postMessage({ type: 'error', generation: msg.generation, message } satisfies WorkerOut)
    }
    return
  }
  if (msg.generation !== currentGen || !ctx) return
  if (mode === 'bin' && binScene) drawBinScene(msg, binScene)
  else if (mode === 'svg') {
    const f = beginFrame(msg)
    paintSvgFallback(ctx, f, svgClipMap, svgItems, new Set(msg.hidden), msg.showWeights)
    const bitmap = canvas.transferToImageBitmap()
    self.postMessage({ type: 'painted', generation: msg.generation, seq: msg.seq, bitmap, paintedView: f.paintedView, cssWidth: f.cssWidth, cssHeight: f.cssHeight } satisfies WorkerOut, { transfer: [bitmap] })
  }
}
