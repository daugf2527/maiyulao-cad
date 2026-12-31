import { LINE_WEIGHTS } from '../../../../shared/types.ts'
import { ApiError } from '../../../lib/api.ts'
import { softenColor } from '../../../lib/colors.ts'
import type { Theme } from '../../../lib/types.ts'

import { decodeXml, pathBbox, textBounds, type Bounds } from './svgPathBounds.ts'

export { decodeXml, pathBbox, textBounds, type Bounds }
export type ClipSpec = { id: string; d: string; rule: 'evenodd' | 'nonzero'; parent: string | null }
type Common = { layer: string; bbox: Bounds; clip: string | null; alpha: number }
export type PathCmd = Common & {
  kind: 'path'
  d: string
  fill: string | null
  fillRule: 'evenodd' | 'nonzero'
  fillAlpha: number
  stroke: string | null
  strokeWidth: number
  strokeAlpha: number
  dash: number[] | null
  lineCap: CanvasLineCap
  lineJoin: CanvasLineJoin
  isWeight: boolean
  nonScaling: boolean
}
export type CircleCmd = Common & {
  kind: 'circle'
  cx: number
  cy: number
  r: number
  fill: string | null
  stroke: string | null
  strokeWidth: number
  strokeAlpha: number
  dash: number[] | null
  isWeight: boolean
  nonScaling: boolean
}
export type RectCmd = Common & {
  kind: 'rect'
  x: number
  y: number
  width: number
  height: number
  fill: string | null
  stroke: string | null
  strokeWidth: number
  isWeight: boolean
  nonScaling: boolean
}
export type TextCmd = Common & {
  kind: 'text'
  text: string
  x: number
  y: number
  fontSize: number
  fill: string
  align: CanvasTextAlign
  textLength: number | null
  underline: boolean
  rotDeg: number
  rotCx: number
  rotCy: number
}
export type DrawCmd = PathCmd | CircleCmd | RectCmd | TextCmd
export type DisplayList = { clips: ClipSpec[]; items: DrawCmd[] }

const SVG_NS = 'http://www.w3.org/2000/svg'
/** Every element that the CLI draws with (`svg_labels.rs`). Anything else is ignored. */
const ELEMENTS = new Set(['svg', 'defs', 'clipPath', 'g', 'path', 'circle', 'rect', 'text'])
const COLOR = /^(none|#[0-9a-f]{3,8})$/i
const CLIP_REF = /^url\(#([\w-]+)\)$/
const ID_OK = /^[\w-]+$/
const ROTATE = /^rotate\(\s*(-?\d+(?:\.\d+)?)\s+(-?\d+(?:\.\d+)?)\s+(-?\d+(?:\.\d+)?)\s*\)$/
const THIN_LINE = 2
/** Default 0.25 mm line-weight width mirrored from `effective_lw_mul` in `render.rs`. */
const DEFAULT_WIDTH = 0.95
const WEIGHT_WIDTHS = new Set(LINE_WEIGHTS.map((weight) => Number(((weight / 25) * DEFAULT_WIDTH).toFixed(2))))
const isLineWeight = (width: number) => width <= DEFAULT_WIDTH || WEIGHT_WIDTHS.has(width)

const BAD_PICTURE = () => new ApiError('BAD_PICTURE', 'The drawing could not be shown.')

/** Fast structural envelope validation without constructing a live DOM tree. */
export function validateSvgEnvelope(source: string): void {
  const open = source.indexOf('<svg')
  if (open < 0 || source.includes('<parsererror') || !source.includes('</svg>')) throw BAD_PICTURE()
  const closeTag = source.indexOf('>', open)
  if (closeTag < 0) throw BAD_PICTURE()
  const header = source.slice(open, closeTag + 1)
  if (!header.includes(SVG_NS)) throw BAD_PICTURE()
}

const ATTR_RE = /([a-zA-Z_:][\w:.-]*)\s*=\s*"([^"]*)"/g

function parseAttrs(raw: string): Record<string, string> {
  const out: Record<string, string> = {}
  ATTR_RE.lastIndex = 0
  let match: RegExpExecArray | null
  while ((match = ATTR_RE.exec(raw)) !== null) out[match[1]!] = decodeXml(match[2]!)
  return out
}

const num = (v: string | undefined, fallback = 0): number => {
  if (v === undefined || v === '') return fallback
  const n = Number(v)
  return Number.isFinite(n) ? n : fallback
}

const colorOf = (raw: string | undefined, theme: Theme): string | null => {
  if (!raw || !COLOR.test(raw) || raw.toLowerCase() === 'none') return null
  return softenColor(raw, theme)
}

const clipIdOf = (raw: string | undefined): string | null => (raw ? (CLIP_REF.exec(raw)?.[1] ?? null) : null)

const dashOf = (raw: string | undefined): number[] | null => {
  if (!raw) return null
  const vals = raw.split(/[\s,]+/).map(Number).filter((v) => Number.isFinite(v) && v >= 0)
  return vals.length >= 2 ? vals : null
}

const capOf = (raw: string | undefined): CanvasLineCap =>
  raw === 'butt' || raw === 'square' || raw === 'round' ? raw : 'round'
const joinOf = (raw: string | undefined): CanvasLineJoin =>
  raw === 'miter' || raw === 'bevel' || raw === 'round' ? raw : 'round'
const alignOf = (raw: string | undefined): CanvasTextAlign =>
  raw === 'end' ? 'right' : raw === 'middle' ? 'center' : 'left'

const TAG_RE = /<(\/?)([a-zA-Z][\w:-]*)([^>]*?)(\/?)>/g

/** Parse and sanitize the CLI SVG into a flat worker-ready display list without `DOMParser`. */
export function parseSvgDisplayList(source: string, theme: Theme): DisplayList {
  validateSvgEnvelope(source)
  const clips: ClipSpec[] = []
  const items: DrawCmd[] = []
  const layerStack: string[] = []
  let inDefs = false
  let activeClip: { id: string; rule: 'evenodd' | 'nonzero'; parent: string | null } | null = null
  let skippedBg = false
  TAG_RE.lastIndex = 0
  let match: RegExpExecArray | null
  while ((match = TAG_RE.exec(source)) !== null) {
    const [isClose, tag, rawAttrs, selfClose] = [match[1] === '/', match[2]!, match[3] ?? '', match[4] === '/']
    if (!ELEMENTS.has(tag)) continue
    if (isClose) {
      if (tag === 'defs') inDefs = false
      else if (tag === 'clipPath') activeClip = null
      else if (tag === 'g' && layerStack.length > 0) layerStack.pop()
      continue
    }
    if (tag === 'defs') {
      if (!selfClose) inDefs = true
      continue
    }
    if (tag === 'clipPath') {
      const a = parseAttrs(rawAttrs)
      if (a.id && ID_OK.test(a.id) && !selfClose) {
        activeClip = { id: a.id, rule: a['clip-rule'] === 'evenodd' ? 'evenodd' : 'nonzero', parent: clipIdOf(a['clip-path']) }
      }
      continue
    }
    if (tag === 'g') {
      const a = parseAttrs(rawAttrs)
      layerStack.push(a['data-layer'] ?? layerStack.at(-1) ?? '0')
      if (selfClose) layerStack.pop()
      continue
    }
    if (tag === 'path' && activeClip) {
      const a = parseAttrs(rawAttrs)
      if (a.d) clips.push({ id: activeClip.id, d: a.d, rule: a['clip-rule'] === 'evenodd' ? 'evenodd' : activeClip.rule, parent: activeClip.parent })
      continue
    }
    if (inDefs) continue
    if (tag === 'rect' && !skippedBg && layerStack.length === 0) {
      skippedBg = true
      continue
    }
    const a = parseAttrs(rawAttrs)
    const layer = layerStack.at(-1) ?? '0'
    const clip = clipIdOf(a['clip-path'])
    if (tag === 'path' && a.d) {
      const sw = num(a['stroke-width'])
      const isWeight = sw > 0 && isLineWeight(sw)
      items.push({
        kind: 'path', layer, bbox: pathBbox(a.d), clip, alpha: 1, d: a.d,
        fill: colorOf(a.fill, theme), fillRule: a['fill-rule'] === 'evenodd' ? 'evenodd' : 'nonzero',
        fillAlpha: num(a['fill-opacity'], 1), stroke: colorOf(a.stroke, theme), strokeWidth: sw,
        strokeAlpha: num(a['stroke-opacity'], 1), dash: dashOf(a['stroke-dasharray']),
        lineCap: capOf(a['stroke-linecap']), lineJoin: joinOf(a['stroke-linejoin']),
        isWeight, nonScaling: sw > 0 && (isWeight || sw <= THIN_LINE),
      })
    } else if (tag === 'circle') {
      const [cx, cy, r, sw] = [num(a.cx), num(a.cy), Math.max(0, num(a.r)), num(a['stroke-width'])]
      const isWeight = sw > 0 && isLineWeight(sw)
      const pad = Math.max(sw, 1)
      items.push({
        kind: 'circle', layer, bbox: [cx - r - pad, cy - r - pad, cx + r + pad, cy + r + pad], clip, alpha: 1,
        cx, cy, r, fill: colorOf(a.fill, theme), stroke: colorOf(a.stroke, theme), strokeWidth: sw,
        strokeAlpha: num(a['stroke-opacity'], 1), dash: dashOf(a['stroke-dasharray']),
        isWeight, nonScaling: sw > 0 && (isWeight || sw <= THIN_LINE),
      })
    } else if (tag === 'rect') {
      const [x, y, width, height, sw] = [num(a.x), num(a.y), num(a.width), num(a.height), num(a['stroke-width'])]
      const isWeight = sw > 0 && isLineWeight(sw)
      items.push({
        kind: 'rect', layer, bbox: [x, y, x + width, y + height], clip, alpha: 1,
        x, y, width, height, fill: colorOf(a.fill, theme), stroke: colorOf(a.stroke, theme),
        strokeWidth: sw, isWeight, nonScaling: sw > 0 && (isWeight || sw <= THIN_LINE),
      })
    } else if (tag === 'text' && !selfClose) {
      const end = source.indexOf('</text>', TAG_RE.lastIndex)
      if (end < 0) continue
      const text = decodeXml(source.slice(TAG_RE.lastIndex, end))
      TAG_RE.lastIndex = end + 7
      if (!text) continue
      const [x, y, fs] = [num(a.x), num(a.y), num(a['font-size'], 10)]
      const tl = a.textLength !== undefined ? num(a.textLength, 0) : 0
      const rot = a.transform ? ROTATE.exec(a.transform) : null
      const [rotDeg, rotCx, rotCy] = rot ? [num(rot[1]), num(rot[2]), num(rot[3])] : [0, x, y]
      const width = tl > 0 ? tl : text.length * fs * 1.15
      items.push({
        kind: 'text', layer, bbox: textBounds(x, y, fs, width, rotDeg, rotCx, rotCy), clip,
        alpha: num(a['fill-opacity'], 1), text, x, y, fontSize: fs,
        fill: colorOf(a.fill, theme) ?? (theme === 'dark' ? '#f7f8f8' : '#0b0b0c'),
        align: alignOf(a['text-anchor']), textLength: tl > 0 ? tl : null,
        underline: a['text-decoration'] === 'underline', rotDeg, rotCx, rotCy,
      })
    }
  }
  return { clips, items }
}
