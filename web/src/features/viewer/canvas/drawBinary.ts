import { ApiError } from '../../../lib/api.ts'
import { softenColor } from '../../../lib/colors.ts'
import type { Theme } from '../../../lib/types.ts'
import {
  compileBatchPath,
  type BinBatch,
  type BinClip,
  type BinStyle,
  type BinText,
  type DrawBinaryScene,
} from './drawBinaryTypes.ts'

export { compileBatchPath, type BinBatch, type BinClip, type BinStyle, type BinText, type DrawBinaryScene }

const MAGIC_CDRW = 0x57524443
const VERSION = 1
const HEADER_BYTES = 68

const SF_HAS_STROKE = 1 << 0
const SF_HAS_FILL = 1 << 1
const SF_EVENODD = 1 << 2
const SF_IS_WEIGHT = 1 << 3
const SF_NON_SCALING = 1 << 4
const SF_BUTT_CAP = 1 << 5

const utf8 = new TextDecoder('utf-8', { fatal: true })
const badBin = (why: string) => new ApiError('BAD_PICTURE', `Invalid draw binary: ${why}`)

function hexOf(rgba: number, theme: Theme): { color: string; alpha: number } {
  const r = rgba & 0xff
  const g = (rgba >>> 8) & 0xff
  const b = (rgba >>> 16) & 0xff
  const a = (rgba >>> 24) & 0xff
  const raw = `#${r.toString(16).padStart(2, '0')}${g.toString(16).padStart(2, '0')}${b.toString(16).padStart(2, '0')}`
  return { color: softenColor(raw, theme), alpha: a / 255 }
}

/** Zero-DOM decoder for `DrawBinaryV1` (`CDRW`) emitted by `draw_binary.rs`. */
export function decodeDrawBinary(buffer: ArrayBuffer, theme: Theme): DrawBinaryScene {
  if (!(buffer instanceof ArrayBuffer) || buffer.byteLength < HEADER_BYTES) throw badBin('truncated header')
  const dv = new DataView(buffer)
  if (dv.getUint32(0, true) !== MAGIC_CDRW) throw badBin('bad magic')
  if (dv.getUint32(4, true) !== VERSION) throw badBin('unsupported version')

  const width = dv.getUint32(8, true)
  const height = dv.getUint32(12, true)
  const elements = dv.getUint32(16, true)
  const rtcX = dv.getFloat64(24, true)
  const rtcY = dv.getFloat64(32, true)
  const layerCount = dv.getUint32(40, true)
  const clipCount = dv.getUint32(44, true)
  const styleCount = dv.getUint32(48, true)
  const batchCount = dv.getUint32(52, true)
  const textCount = dv.getUint32(56, true)
  const dashFloatCount = dv.getUint32(60, true)
  const stringsByteLen = dv.getUint32(64, true)

  let off = HEADER_BYTES
  const ensure = (bytes: number) => {
    if (off + bytes > buffer.byteLength) throw badBin('truncated body')
  }
  ensure(stringsByteLen)
  const strBytes = new Uint8Array(buffer, off, stringsByteLen)
  off += stringsByteLen
  off += (4 - (off % 4)) % 4

  ensure(layerCount * 4 + textCount * 4 + dashFloatCount * 4)
  const layerEnds = new Uint32Array(buffer, off, layerCount)
  off += layerCount * 4
  const textEnds = new Uint32Array(buffer, off, textCount)
  off += textCount * 4
  const dashFloats = new Float32Array(buffer, off, dashFloatCount)
  off += dashFloatCount * 4

  const layers: string[] = new Array(layerCount)
  const textStrings: string[] = new Array(textCount)
  let sCur = 0
  let li = 0
  let ti = 0
  while (li < layerCount || ti < textCount) {
    const lEnd = li < layerCount ? layerEnds[li]! : Infinity
    const tEnd = ti < textCount ? textEnds[ti]! : Infinity
    if (lEnd <= tEnd) {
      if (lEnd < sCur || lEnd > stringsByteLen) throw badBin('bad layer string offset')
      layers[li] = utf8.decode(strBytes.subarray(sCur, lEnd))
      sCur = lEnd
      li += 1
    } else {
      if (tEnd < sCur || tEnd > stringsByteLen) throw badBin('bad text string offset')
      textStrings[ti] = utf8.decode(strBytes.subarray(sCur, tEnd))
      sCur = tEnd
      ti += 1
    }
  }

  const clips: BinClip[] = new Array(clipCount)
  for (let i = 0; i < clipCount; i += 1) {
    ensure(12)
    const parentIdx = dv.getInt32(off, true)
    if (parentIdx < -1 || parentIdx >= clipCount || parentIdx === i) throw badBin('clip parent out of bounds')
    const rule = dv.getUint32(off + 4, true) === 1 ? 'evenodd' : 'nonzero'
    const ringCount = dv.getUint32(off + 8, true)
    off += 12
    const rings: Float32Array[] = new Array(ringCount)
    for (let r = 0; r < ringCount; r += 1) {
      ensure(4)
      const ptCount = dv.getUint32(off, true)
      off += 4
      const floats = ptCount * 2
      ensure(floats * 4)
      rings[r] = new Float32Array(buffer, off, floats)
      off += floats * 4
    }
    clips[i] = { parentIdx, rule, rings }
  }

  ensure(styleCount * 24)
  const styles: BinStyle[] = new Array(styleCount)
  for (let i = 0; i < styleCount; i += 1) {
    const sRgba = dv.getUint32(off, true)
    const fRgba = dv.getUint32(off + 4, true)
    const strokeWidth = dv.getFloat32(off + 8, true)
    const flags = dv.getUint32(off + 12, true)
    const dashStart = dv.getUint32(off + 16, true)
    const dashLen = dv.getUint32(off + 20, true)
    off += 24
    const stroke = (flags & SF_HAS_STROKE) !== 0 ? hexOf(sRgba, theme) : null
    const fill = (flags & SF_HAS_FILL) !== 0 ? hexOf(fRgba, theme) : null
    if (dashLen > 0 && dashStart + dashLen > dashFloatCount) throw badBin('dash slice out of bounds')
    const dash = dashLen >= 2
      ? Array.from(dashFloats.subarray(dashStart, dashStart + dashLen))
      : null
    styles[i] = {
      stroke: stroke?.color ?? null,
      strokeAlpha: stroke?.alpha ?? 1,
      fill: fill?.color ?? null,
      fillAlpha: fill?.alpha ?? 1,
      fillRule: (flags & SF_EVENODD) !== 0 ? 'evenodd' : 'nonzero',
      strokeWidth,
      isWeight: (flags & SF_IS_WEIGHT) !== 0,
      nonScaling: (flags & SF_NON_SCALING) !== 0,
      buttCap: (flags & SF_BUTT_CAP) !== 0,
      dash,
    }
  }

  const batches: BinBatch[] = new Array(batchCount)
  for (let i = 0; i < batchCount; i += 1) {
    ensure(36)
    const orderSeq = dv.getUint32(off, true)
    const layerIdx = dv.getUint16(off + 4, true)
    const styleIdx = dv.getUint16(off + 6, true)
    const clipIdx = dv.getInt32(off + 8, true)
    if (layerIdx >= layerCount) throw badBin('batch layerIdx out of bounds')
    if (styleIdx >= styleCount) throw badBin('batch styleIdx out of bounds')
    if (clipIdx < -1 || clipIdx >= clipCount) throw badBin('batch clipIdx out of bounds')
    const x0 = dv.getFloat32(off + 12, true)
    const y0 = dv.getFloat32(off + 16, true)
    const x1 = dv.getFloat32(off + 20, true)
    const y1 = dv.getFloat32(off + 24, true)
    const subCount = dv.getUint32(off + 28, true)
    const floatCount = dv.getUint32(off + 32, true)
    off += 36
    ensure((subCount + floatCount) * 4)
    const subpaths = new Uint32Array(buffer, off, subCount)
    off += subCount * 4
    const coords = new Float32Array(buffer, off, floatCount)
    off += floatCount * 4
    batches[i] = { orderSeq, layerIdx, styleIdx, clipIdx, x0, y0, x1, y1, subpaths, coords }
  }

  ensure(textCount * 60)
  const texts: BinText[] = new Array(textCount)
  for (let i = 0; i < textCount; i += 1) {
    const text = textStrings[i]!
    const orderSeq = dv.getUint32(off, true)
    const layerIdx = dv.getUint16(off + 4, true)
    const flags = dv.getUint16(off + 6, true)
    const clipIdx = dv.getInt32(off + 8, true)
    if (layerIdx >= layerCount) throw badBin('text layerIdx out of bounds')
    if (clipIdx < -1 || clipIdx >= clipCount) throw badBin('text clipIdx out of bounds')
    const col = hexOf(dv.getUint32(off + 12, true), theme)
    const align: CanvasTextAlign = (flags & 3) === 2 ? 'right' : (flags & 3) === 1 ? 'center' : 'left'
    texts[i] = {
      orderSeq,
      layerIdx,
      align,
      underline: (flags & 4) !== 0,
      clipIdx,
      color: col.color,
      alpha: col.alpha,
      x: dv.getFloat32(off + 16, true),
      y: dv.getFloat32(off + 20, true),
      fontSize: dv.getFloat32(off + 24, true),
      textLength: dv.getFloat32(off + 28, true),
      rotDeg: dv.getFloat32(off + 32, true),
      rotCx: dv.getFloat32(off + 36, true),
      rotCy: dv.getFloat32(off + 40, true),
      x0: dv.getFloat32(off + 44, true),
      y0: dv.getFloat32(off + 48, true),
      x1: dv.getFloat32(off + 52, true),
      y1: dv.getFloat32(off + 56, true),
      text,
    }
    off += 60
  }
  return { width, height, elements, rtcX, rtcY, layers, clips, styles, batches, texts }
}
