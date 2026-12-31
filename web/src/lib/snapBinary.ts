import type { Edge, SnapGeometry } from '../../shared/types.ts'
import { ApiError } from './api.ts'
import { pointAt } from './edges.ts'

const HEADER_BYTES = 32
const MAGIC_SNAP = 0x50414e53
const SNAP_VERSION = 1
const OBJECT_RECORD_BYTES = 8
const SEG_FLOATS = 4
const ARC_FLOATS = 5
const END_FLOATS = 2
const META_U32S = 2

const utf8 = new TextDecoder('utf-8', { fatal: true })
type OwnedEdge = SnapGeometry['edges'][number]

export type SnapHeader = {
  layerCount: number
  objectCount: number
  segCount: number
  arcCount: number
  endCount: number
  stringsByteLen: number
  layerLensOffset: number
  objectRecsOffset: number
  stringsOffset: number
  segCoordsOffset: number
  segMetaOffset: number
  arcCoordsOffset: number
  arcMetaOffset: number
  endCoordsOffset: number
  endMetaOffset: number
}

export const badSnap = (reason: string) => new ApiError('BAD_SNAP', `Invalid snap binary: ${reason}`)

export function parseSnapHeader(buffer: ArrayBuffer): SnapHeader {
  if (!(buffer instanceof ArrayBuffer) || buffer.byteLength < HEADER_BYTES) throw badSnap('truncated header')
  const view = new DataView(buffer)
  if (view.getUint32(0, true) !== MAGIC_SNAP) throw badSnap('bad magic')
  if (view.getUint32(4, true) !== SNAP_VERSION) throw badSnap('unsupported version')

  const layerCount = view.getUint32(8, true)
  const objectCount = view.getUint32(12, true)
  const segCount = view.getUint32(16, true)
  const arcCount = view.getUint32(20, true)
  const endCount = view.getUint32(24, true)
  const stringsByteLen = view.getUint32(28, true)

  const layerLensOffset = HEADER_BYTES
  const objectRecsOffset = layerLensOffset + layerCount * 4
  const stringsOffset = objectRecsOffset + objectCount * OBJECT_RECORD_BYTES
  const afterStrings = stringsOffset + stringsByteLen
  // Align relative to ArrayBuffer start so Float64Array views never raise RangeError when layerCount is odd.
  const segCoordsOffset = afterStrings + ((8 - (afterStrings % 8)) % 8)
  const segMetaOffset = segCoordsOffset + segCount * SEG_FLOATS * 8
  const arcCoordsOffset = segMetaOffset + segCount * META_U32S * 4
  const arcMetaOffset = arcCoordsOffset + arcCount * ARC_FLOATS * 8
  const endCoordsOffset = arcMetaOffset + arcCount * META_U32S * 4
  const endMetaOffset = endCoordsOffset + endCount * END_FLOATS * 8
  const totalBytes = endMetaOffset + endCount * META_U32S * 4

  if (buffer.byteLength !== totalBytes) throw badSnap('size mismatch')
  return {
    layerCount, objectCount, segCount, arcCount, endCount, stringsByteLen,
    layerLensOffset, objectRecsOffset, stringsOffset,
    segCoordsOffset, segMetaOffset, arcCoordsOffset, arcMetaOffset, endCoordsOffset, endMetaOffset,
  }
}

/** Fast ASCII decoder for handles/etypes with strict UTF-8 fallback when any byte >= 0x80. */
function decodeAsciiOrUtf8(bytes: Uint8Array, start: number, len: number): string {
  for (let i = start; i < start + len; i += 1) {
    if (bytes[i]! >= 0x80) {
      try { return utf8.decode(bytes.subarray(start, start + len)) } catch { throw badSnap('invalid UTF-8') }
    }
  }
  let out = ''
  const end = start + len
  for (let i = start; i < end; i += 1) out += String.fromCharCode(bytes[i]!)
  return out
}

export function decodeSnapStrings(buffer: ArrayBuffer, h: SnapHeader) {
  const view = new DataView(buffer)
  const layerStrLens = new Uint32Array(buffer, h.layerLensOffset, h.layerCount)
  const stringsBlob = new Uint8Array(buffer, h.stringsOffset, h.stringsByteLen)
  let cursor = 0

  const take = (len: number, allowAsciiFast: boolean): string => {
    if (cursor + len > h.stringsByteLen) throw badSnap('string exceeds blob')
    const start = cursor
    cursor += len
    if (allowAsciiFast) return decodeAsciiOrUtf8(stringsBlob, start, len)
    try { return utf8.decode(stringsBlob.subarray(start, cursor)) } catch { throw badSnap('invalid UTF-8') }
  }

  const layers: string[] = new Array(h.layerCount)
  for (let i = 0; i < h.layerCount; i += 1) layers[i] = take(layerStrLens[i]!, false)

  const objects: SnapGeometry['objects'] = new Array(h.objectCount)
  for (let i = 0; i < h.objectCount; i += 1) {
    const recOff = h.objectRecsOffset + i * OBJECT_RECORD_BYTES
    const handleLen = view.getUint16(recOff, true)
    const etypeLen = view.getUint16(recOff + 2, true)
    const closed = view.getUint8(recOff + 4) !== 0
    objects[i] = { handle_hex: take(handleLen, true), etype: take(etypeLen, true), closed }
  }
  if (cursor !== h.stringsByteLen) throw badSnap('unconsumed string bytes')
  return { layers, objects }
}

export const checkFinite4 = (a: number, b: number, c: number, d: number) => {
  if (!Number.isFinite(a) || !Number.isFinite(b) || !Number.isFinite(c) || !Number.isFinite(d)) {
    throw badSnap('non-finite coordinate')
  }
}

export const checkFinite5 = (a: number, b: number, c: number, d: number, e: number) => {
  if (!Number.isFinite(a) || !Number.isFinite(b) || !Number.isFinite(c) || !Number.isFinite(d) || !Number.isFinite(e)) {
    throw badSnap('non-finite coordinate')
  }
}

export const checkIndex = (layer: number, owner: number, h: SnapHeader) => {
  if (layer >= h.layerCount || owner >= h.objectCount) throw badSnap('index out of bounds')
}

export function mergeEdgeChain(list: OwnedEdge[], segCount: number): OwnedEdge[] {
  const segs = list.slice(0, segCount)
  const arcs = list.slice(segCount)
  const tryMerge = (startWithSeg: boolean): OwnedEdge[] | null => {
    const out: OwnedEdge[] = []
    let si = 0
    let ai = 0
    out.push(startWithSeg ? segs[si++]! : arcs[ai++]!)
    let curEnd = pointAt(out[0]!, 1)
    while (si < segs.length || ai < arcs.length) {
      const s = si < segs.length ? pointAt(segs[si]!, 0) : null
      const a = ai < arcs.length ? pointAt(arcs[ai]!, 0) : null
      const dSeg = s ? Math.hypot(s.x - curEnd.x, s.y - curEnd.y) : Infinity
      const dArc = a ? Math.hypot(a.x - curEnd.x, a.y - curEnd.y) : Infinity
      const tol = Math.max(1, Math.abs(curEnd.x), Math.abs(curEnd.y)) * 1e-5
      if (Math.min(dSeg, dArc) > tol) return null
      const next = dSeg <= dArc ? segs[si++]! : arcs[ai++]!
      out.push(next)
      curEnd = pointAt(next, 1)
    }
    return out
  }
  return tryMerge(true) ?? tryMerge(false) ?? list
}

/** Eagerly decode `SnapBinaryV1` into `SnapGeometry` (used in Node/jsdom tests and fallback). */
export function decodeSnapBinary(buffer: ArrayBuffer): SnapGeometry {
  const h = parseSnapHeader(buffer)
  const { layers, objects } = decodeSnapStrings(buffer, h)
  const segCoords = new Float64Array(buffer, h.segCoordsOffset, h.segCount * SEG_FLOATS)
  const segMeta = new Uint32Array(buffer, h.segMetaOffset, h.segCount * META_U32S)
  const arcCoords = new Float64Array(buffer, h.arcCoordsOffset, h.arcCount * ARC_FLOATS)
  const arcMeta = new Uint32Array(buffer, h.arcMetaOffset, h.arcCount * META_U32S)
  const endCoords = new Float64Array(buffer, h.endCoordsOffset, h.endCount * END_FLOATS)
  const endMeta = new Uint32Array(buffer, h.endMetaOffset, h.endCount * META_U32S)

  const byOwner = new Map<number, OwnedEdge[]>()
  const segCountByOwner = new Map<number, number>()
  const pushEdge = (edge: OwnedEdge, isSeg: boolean) => {
    let list = byOwner.get(edge.owner)
    if (!list) { list = []; byOwner.set(edge.owner, list) }
    list.push(edge)
    if (isSeg) segCountByOwner.set(edge.owner, (segCountByOwner.get(edge.owner) ?? 0) + 1)
  }
  for (let i = 0; i < h.segCount; i += 1) {
    const c = i * SEG_FLOATS
    const m = i * META_U32S
    const [ax, ay, bx, by] = [segCoords[c]!, segCoords[c + 1]!, segCoords[c + 2]!, segCoords[c + 3]!]
    const [layer, owner] = [segMeta[m]!, segMeta[m + 1]!]
    checkFinite4(ax, ay, bx, by); checkIndex(layer, owner, h)
    pushEdge({ a: [ax, ay], b: [bx, by], layer, owner }, true)
  }
  for (let i = 0; i < h.arcCount; i += 1) {
    const c = i * ARC_FLOATS
    const m = i * META_U32S
    const [cx, cy, r, start, sweep] = [arcCoords[c]!, arcCoords[c + 1]!, arcCoords[c + 2]!, arcCoords[c + 3]!, arcCoords[c + 4]!]
    const [layer, owner] = [arcMeta[m]!, arcMeta[m + 1]!]
    checkFinite5(cx, cy, r, start, sweep); checkIndex(layer, owner, h)
    pushEdge({ center: [cx, cy], radius: r, start, sweep, layer, owner }, false)
  }
  const edges: OwnedEdge[] = []
  for (let owner = 0; owner < objects.length; owner += 1) {
    const list = byOwner.get(owner)
    if (!list) continue
    const sc = segCountByOwner.get(owner) ?? 0
    if (sc > 0 && sc < list.length) edges.push(...mergeEdgeChain(list, sc))
    else edges.push(...list)
  }
  const ends: SnapGeometry['ends'] = new Array(h.endCount)
  for (let i = 0; i < h.endCount; i += 1) {
    const c = i * END_FLOATS
    const m = i * META_U32S
    const [x, y] = [endCoords[c]!, endCoords[c + 1]!]
    const [layer, owner] = [endMeta[m]!, endMeta[m + 1]!]
    if (!Number.isFinite(x) || !Number.isFinite(y)) throw badSnap('non-finite coordinate')
    checkIndex(layer, owner, h)
    ends[i] = { at: [x, y], layer, owner }
  }
  return { layers, objects, edges, ends } as SnapGeometry & { edges: (Edge & { layer: number; owner: number })[] }
}
