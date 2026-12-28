import type { Arc, SnapGeometry, Vec } from '../../shared/types.ts'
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

type Header = {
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

const badSnap = (reason: string) => new ApiError('BAD_SNAP', `Invalid snap binary: ${reason}`)

function parseHeader(buffer: ArrayBuffer): Header {
  if (!(buffer instanceof ArrayBuffer) || buffer.byteLength < HEADER_BYTES) {
    throw badSnap('truncated header')
  }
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
  // Align relative to the ArrayBuffer start so Float64Array views never raise RangeError when layerCount is odd.
  const segCoordsOffset = afterStrings + ((8 - (afterStrings % 8)) % 8)
  const segMetaOffset = segCoordsOffset + segCount * SEG_FLOATS * 8
  const arcCoordsOffset = segMetaOffset + segCount * META_U32S * 4
  const arcMetaOffset = arcCoordsOffset + arcCount * ARC_FLOATS * 8
  const endCoordsOffset = arcMetaOffset + arcCount * META_U32S * 4
  const endMetaOffset = endCoordsOffset + endCount * END_FLOATS * 8
  const totalBytes = endMetaOffset + endCount * META_U32S * 4

  if (buffer.byteLength !== totalBytes) throw badSnap('size mismatch')
  return {
    layerCount,
    objectCount,
    segCount,
    arcCount,
    endCount,
    stringsByteLen,
    layerLensOffset,
    objectRecsOffset,
    stringsOffset,
    segCoordsOffset,
    segMetaOffset,
    arcCoordsOffset,
    arcMetaOffset,
    endCoordsOffset,
    endMetaOffset,
  }
}

function decodeStrings(buffer: ArrayBuffer, h: Header) {
  const view = new DataView(buffer)
  const layerStrLens = new Uint32Array(buffer, h.layerLensOffset, h.layerCount)
  const stringsBlob = new Uint8Array(buffer, h.stringsOffset, h.stringsByteLen)
  let cursor = 0

  const take = (len: number): string => {
    if (cursor + len > h.stringsByteLen) throw badSnap('string exceeds blob')
    const slice = stringsBlob.subarray(cursor, cursor + len)
    cursor += len
    try {
      return utf8.decode(slice)
    } catch {
      throw badSnap('invalid UTF-8')
    }
  }

  const layers: string[] = new Array(h.layerCount)
  for (let i = 0; i < h.layerCount; i += 1) {
    layers[i] = take(layerStrLens[i]!)
  }

  const objects: SnapGeometry['objects'] = new Array(h.objectCount)
  for (let i = 0; i < h.objectCount; i += 1) {
    const recOff = h.objectRecsOffset + i * OBJECT_RECORD_BYTES
    const handleLen = view.getUint16(recOff, true)
    const etypeLen = view.getUint16(recOff + 2, true)
    const closed = view.getUint8(recOff + 4) !== 0
    objects[i] = { handle_hex: take(handleLen), etype: take(etypeLen), closed }
  }

  if (cursor !== h.stringsByteLen) throw badSnap('unconsumed string bytes')
  return { layers, objects }
}

function checkIndex(layer: number, owner: number, h: Header) {
  if (layer >= h.layerCount || owner >= h.objectCount) throw badSnap('index out of bounds')
}

function checkFinite(values: number[]) {
  for (const v of values) {
    if (!Number.isFinite(v)) throw badSnap('non-finite coordinate')
  }
}

/** Rebuilds sequential edge order for polylines that contain both segments and arcs. */
function mergeChain(list: OwnedEdge[], segCount: number): OwnedEdge[] {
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

function readGeometry(buffer: ArrayBuffer, h: Header, objects: SnapGeometry['objects']) {
  const segCoords = new Float64Array(buffer, h.segCoordsOffset, h.segCount * SEG_FLOATS)
  const segMeta = new Uint32Array(buffer, h.segMetaOffset, h.segCount * META_U32S)
  const arcCoords = new Float64Array(buffer, h.arcCoordsOffset, h.arcCount * ARC_FLOATS)
  const arcMeta = new Uint32Array(buffer, h.arcMetaOffset, h.arcCount * META_U32S)
  const endCoords = new Float64Array(buffer, h.endCoordsOffset, h.endCount * END_FLOATS)
  const endMeta = new Uint32Array(buffer, h.endMetaOffset, h.endCount * META_U32S)

  const buckets: OwnedEdge[][] = Array.from({ length: h.objectCount }, () => [])
  const segCounts = new Uint32Array(h.objectCount)
  const mixed = new Set<number>()

  for (let i = 0; i < h.segCount; i += 1) {
    const c = i * SEG_FLOATS
    const m = i * META_U32S
    const ax = segCoords[c]!
    const ay = segCoords[c + 1]!
    const bx = segCoords[c + 2]!
    const by = segCoords[c + 3]!
    const layer = segMeta[m]!
    const owner = segMeta[m + 1]!
    checkIndex(layer, owner, h)
    checkFinite([ax, ay, bx, by])
    segCounts[owner]! += 1
    buckets[owner]!.push({ a: [ax, ay] as Vec, b: [bx, by] as Vec, layer, owner })
  }

  for (let i = 0; i < h.arcCount; i += 1) {
    const c = i * ARC_FLOATS
    const m = i * META_U32S
    const cx = arcCoords[c]!
    const cy = arcCoords[c + 1]!
    const radius = arcCoords[c + 2]!
    const start = arcCoords[c + 3]!
    const sweep = arcCoords[c + 4]!
    const layer = arcMeta[m]!
    const owner = arcMeta[m + 1]!
    checkIndex(layer, owner, h)
    checkFinite([cx, cy, radius, start, sweep])
    if (segCounts[owner]! > 0) mixed.add(owner)
    const arc: Arc & { layer: number; owner: number } = { center: [cx, cy], radius, start, sweep, layer, owner }
    buckets[owner]!.push(arc)
  }

  for (const owner of mixed) {
    const etype = objects[owner]!.etype
    if (etype === 'LWPOLYLINE' || etype === 'POLYLINE') {
      buckets[owner] = mergeChain(buckets[owner]!, segCounts[owner]!)
    }
  }

  const edges: OwnedEdge[] = []
  for (const group of buckets) {
    for (const edge of group) edges.push(edge)
  }

  const ends: SnapGeometry['ends'] = new Array(h.endCount)
  for (let i = 0; i < h.endCount; i += 1) {
    const c = i * END_FLOATS
    const m = i * META_U32S
    const x = endCoords[c]!
    const y = endCoords[c + 1]!
    const layer = endMeta[m]!
    const owner = endMeta[m + 1]!
    checkIndex(layer, owner, h)
    checkFinite([x, y])
    ends[i] = { at: [x, y], layer, owner }
  }

  return { edges, ends }
}

/** Decodes a little-endian `SnapBinaryV1` payload into exact `SnapGeometry`. */
export function decodeSnapBinary(buffer: ArrayBuffer): SnapGeometry {
  const header = parseHeader(buffer)
  const { layers, objects } = decodeStrings(buffer, header)
  const { edges, ends } = readGeometry(buffer, header, objects)
  return { layers, objects, edges, ends }
}
