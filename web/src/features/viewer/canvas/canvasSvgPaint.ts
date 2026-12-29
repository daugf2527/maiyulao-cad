import type { ClipSpec, DrawCmd } from './svgDisplayList.ts'
import type { View } from './view.ts'

export type CompiledSvgClip = { path: Path2D; rule: 'evenodd' | 'nonzero'; parent: string | null }
export type CompiledSvgCmd = DrawCmd & { path2d?: Path2D }
export type FrameInfo = {
  cssWidth: number
  cssHeight: number
  pxW: number
  pxH: number
  k: number
  effScale: number
  paintedView: View
  vx0: number
  vy0: number
  vx1: number
  vy1: number
}

const FONT_FAMILY = "'Noto Sans CJK SC', 'PingFang SC', 'Microsoft YaHei', sans-serif"

export function compileSvgClips(specs: ClipSpec[]): Map<string, CompiledSvgClip> {
  const out = new Map<string, CompiledSvgClip>()
  for (const s of specs) out.set(s.id, { path: new Path2D(s.d), rule: s.rule, parent: s.parent })
  return out
}

function svgClipChain(map: Map<string, CompiledSvgClip>, id: string): CompiledSvgClip[] {
  const chain: CompiledSvgClip[] = []
  let cur: string | null = id
  const seen = new Set<string>()
  while (cur && !seen.has(cur)) {
    seen.add(cur)
    const entry = map.get(cur)
    if (!entry) break
    chain.push(entry)
    cur = entry.parent
  }
  chain.reverse()
  return chain
}

export function paintSvgFallback(
  ctx: OffscreenCanvasRenderingContext2D,
  f: FrameInfo,
  clips: Map<string, CompiledSvgClip>,
  items: CompiledSvgCmd[],
  hidden: Set<string>,
  showWeights: boolean,
) {
  const minSpan = 0.35 / f.k
  ctx.setTransform(1, 0, 0, 1, 0, 0)
  ctx.clearRect(0, 0, f.pxW, f.pxH)
  ctx.setTransform(f.effScale, 0, 0, f.effScale, -f.vx0 * f.effScale, -f.vy0 * f.effScale)
  let activeClip: string | null = null
  let lastFont = ''
  const switchClip = (next: string | null) => {
    if (next === activeClip) return
    if (activeClip !== null) ctx.restore()
    activeClip = next
    if (next !== null) {
      ctx.save()
      lastFont = ''
      for (const c of svgClipChain(clips, next)) ctx.clip(c.path, c.rule)
    }
  }
  for (let i = 0; i < items.length; i += 1) {
    const it = items[i]!
    if (hidden.has(it.layer)) continue
    const [bx0, by0, bx1, by1] = it.bbox
    if (bx1 < f.vx0 || bx0 > f.vx1 || by1 < f.vy0 || by0 > f.vy1) continue
    if (it.kind === 'text') {
      if (it.fontSize * f.k < 1.8) continue
      switchClip(it.clip)
      ctx.globalAlpha = it.alpha
      ctx.fillStyle = it.fill
      const nf = `${it.fontSize}px ${FONT_FAMILY}`
      if (nf !== lastFont) { ctx.font = nf; lastFont = nf }
      ctx.textAlign = it.align
      ctx.textBaseline = 'alphabetic'
      if (Math.abs(it.rotDeg) > 0.5) {
        ctx.save(); ctx.translate(it.rotCx, it.rotCy); ctx.rotate((it.rotDeg * Math.PI) / 180); ctx.translate(-it.rotCx, -it.rotCy)
        if (it.textLength) ctx.fillText(it.text, it.x, it.y, it.textLength); else ctx.fillText(it.text, it.x, it.y)
        ctx.restore()
      } else if (it.textLength) ctx.fillText(it.text, it.x, it.y, it.textLength)
      else ctx.fillText(it.text, it.x, it.y)
    } else if ((it.kind === 'path' || it.kind === 'circle') && it.path2d) {
      if (!it.fill && bx1 - bx0 < minSpan && by1 - by0 < minSpan) continue
      switchClip(it.clip)
      if (it.kind === 'path' && it.fill) { ctx.globalAlpha = it.fillAlpha; ctx.fillStyle = it.fill; ctx.fill(it.path2d, it.fillRule) }
      else if (it.kind === 'circle' && it.fill) { ctx.globalAlpha = 1; ctx.fillStyle = it.fill; ctx.fill(it.path2d) }
      if (it.stroke && it.strokeWidth > 0) {
        ctx.globalAlpha = it.strokeAlpha
        ctx.strokeStyle = it.stroke
        ctx.lineCap = it.kind === 'path' ? it.lineCap : 'round'
        ctx.lineJoin = it.kind === 'path' ? it.lineJoin : 'round'
        const baseW = !showWeights && it.isWeight ? 1 : it.strokeWidth
        ctx.lineWidth = it.nonScaling ? baseW / f.k : baseW
        ctx.setLineDash(it.dash ? (it.nonScaling ? it.dash.map((v) => v / f.k) : it.dash) : [])
        ctx.stroke(it.path2d)
      }
    } else if (it.kind === 'rect') {
      switchClip(it.clip)
      ctx.globalAlpha = 1
      if (it.fill) { ctx.fillStyle = it.fill; ctx.fillRect(it.x, it.y, it.width, it.height) }
      if (it.stroke && it.strokeWidth > 0) {
        ctx.strokeStyle = it.stroke
        const bw = !showWeights && it.isWeight ? 1 : it.strokeWidth
        ctx.lineWidth = it.nonScaling ? bw / f.k : bw
        ctx.setLineDash([])
        ctx.strokeRect(it.x, it.y, it.width, it.height)
      }
    }
  }
  switchClip(null)
  ctx.globalAlpha = 1
}
