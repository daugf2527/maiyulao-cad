import Flatbush from 'flatbush'
import { contains, overlaps, boxSize } from '../../shared/box.ts'
import type { Box, Entity, Part, Vec } from '../../shared/types.ts'
import { checkStringIndex, validateCsrStarts, validateStringEnds } from './binaryValidation.ts'
import type { Units } from './types.ts'

const PICK_MAGIC = 0x4b435043 // "CPCK" little-endian
const PICK_VERSION = 1
const PICK_HEADER_BYTES = 56
const FLAT_THRESHOLD = 250
const decoder = new TextDecoder('utf-8', { fatal: true })

export type WirePart = Omit<Part, 'flatPoints'> & { fpOff?: number; fpLen?: number }
export type WireEntity = Omit<Entity, 'parts'> & { parts: WirePart[] }
export type PickWireResult = {
  units: Units
  entities: WireEntity[]
  truncated: boolean
  packedCoords: Float64Array | null
}

export type PickScene = {
  units: Units
  rtcX: number
  rtcY: number
  entityCount: number
  partCount: number
  entLenArea: Float64Array
  entInts: Int32Array
  entBbox: Float32Array
  entPartStarts: Uint32Array
  partMeta: Uint32Array
  partBbox: Float32Array
  partPtStarts: Uint32Array
  coords: Float32Array
  strEnds: Uint32Array
  strBlob: Uint8Array
  strCache: (string | undefined)[]
  tree: Flatbush | null
  handleToEntity: Map<string, number>
}

function getStr(s: PickScene, idx: number): string {
  checkStringIndex(idx, s.strEnds.length, false, 'Pick')
  const cached = s.strCache[idx]
  if (cached !== undefined) return cached
  const start = idx === 0 ? 0 : s.strEnds[idx - 1]!
  const end = s.strEnds[idx]!
  const text = decoder.decode(s.strBlob.subarray(start, end))
  s.strCache[idx] = text
  return text
}

function segTouches(x0: number, y0: number, x1: number, y1: number, ax: number, ay: number, bx: number, by: number): boolean {
  const dx = bx - ax
  const dy = by - ay
  let t0 = 0
  let t1 = 1
  for (let i = 0; i < 4; i += 1) {
    const p = i === 0 ? -dx : i === 1 ? dx : i === 2 ? -dy : dy
    const q = i === 0 ? ax - x0 : i === 1 ? x1 - ax : i === 2 ? ay - y0 : y1 - ay
    if (p === 0) {
      if (q < 0) return false
    } else if (p < 0) {
      const r = q / p
      if (r > t0) t0 = r
    } else {
      const r = q / p
      if (r < t1) t1 = r
    }
  }
  return t0 <= t1
}

function partIntersectsRtc(s: PickScene, pi: number, rx0: number, ry0: number, rx1: number, ry1: number): boolean {
  const bo = pi * 4
  if (s.partBbox[bo + 2]! < rx0 || s.partBbox[bo]! > rx1 || s.partBbox[bo + 3]! < ry0 || s.partBbox[bo + 1]! > ry1) {
    return false
  }
  const flags = s.partMeta[bo + 3]!
  if ((flags & 2) === 0) return true
  const ps = s.partPtStarts[pi]!
  const pe = s.partPtStarts[pi + 1]!
  if (pe - ps < 2) return true
  const c = s.coords
  for (let k = ps + 1; k < pe; k += 1) {
    const i0 = (k - 1) * 2
    const i1 = k * 2
    if (segTouches(rx0, ry0, rx1, ry1, c[i0]!, c[i0 + 1]!, c[i1]!, c[i1 + 1]!)) return true
  }
  if ((flags & 1) !== 0 || getStr(s, s.partMeta[bo + 1]!) === 'CIRCLE') {
    const last = (pe - 1) * 2
    const first = ps * 2
    return segTouches(rx0, ry0, rx1, ry1, c[last]!, c[last + 1]!, c[first]!, c[first + 1]!)
  }
  return false
}

function worldBoxOf(arr: Float32Array, off: number, rtcX: number, rtcY: number): Box {
  return [rtcX + arr[off]!, rtcY + arr[off + 1]!, rtcX + arr[off + 2]!, rtcY + arr[off + 3]!]
}

function searchPad(v: number): number {
  return Math.max(1e-4, Math.abs(v) * 1e-6)
}

/** Decode an aligned `CPCK` v1 binary buffer into a typed-array `PickScene` with `Flatbush` index. */
export function decodePickBinary(buffer: ArrayBuffer): PickScene {
  if (buffer.byteLength < PICK_HEADER_BYTES) throw new Error('Pick binary truncated header')
  const dv = new DataView(buffer)
  if (dv.getUint32(0, true) !== PICK_MAGIC || dv.getUint32(4, true) !== PICK_VERSION) {
    throw new Error('Unsupported pick binary header')
  }
  const sc = dv.getUint32(8, true)
  const ec = dv.getUint32(12, true)
  const pc = dv.getUint32(16, true)
  const ptc = dv.getUint32(20, true)
  const unitsNameIdx = dv.getUint32(24, true)
  const blobLen = dv.getUint32(28, true)
  const toMetersRaw = dv.getFloat64(32, true)
  const rtcX = dv.getFloat64(40, true)
  const rtcY = dv.getFloat64(48, true)

  const laOff = PICK_HEADER_BYTES
  const intsOff = laOff + ec * 16
  const eboxOff = intsOff + ec * 24
  const epsOff = eboxOff + ec * 16
  const pmOff = epsOff + (ec + 1) * 4
  const pboxOff = pmOff + pc * 16
  const ppsOff = pboxOff + pc * 16
  const coordsOff = ppsOff + (pc + 1) * 4
  const sendsOff = coordsOff + ptc * 8
  const blobOff = sendsOff + sc * 4
  if (blobOff + blobLen !== buffer.byteLength) {
    throw new Error(`Pick binary length mismatch: expected ${blobOff + blobLen}, got ${buffer.byteLength}`)
  }

  const entLenArea = new Float64Array(buffer, laOff, ec * 2)
  const entInts = new Int32Array(buffer, intsOff, ec * 6)
  const entBbox = new Float32Array(buffer, eboxOff, ec * 4)
  const entPartStarts = new Uint32Array(buffer, epsOff, ec + 1)
  validateCsrStarts(entPartStarts, ec, pc, 'Pick')
  const partMeta = new Uint32Array(buffer, pmOff, pc * 4)
  const partBbox = new Float32Array(buffer, pboxOff, pc * 4)
  const partPtStarts = new Uint32Array(buffer, ppsOff, pc + 1)
  validateCsrStarts(partPtStarts, pc, ptc, 'Pick parts')
  const coords = new Float32Array(buffer, coordsOff, ptc * 2)
  const strEnds = new Uint32Array(buffer, sendsOff, sc)
  validateStringEnds(strEnds, blobLen, 'Pick')
  const strBlob = new Uint8Array(buffer, blobOff, blobLen)

  for (let ei = 0; ei < ec; ei += 1) {
    const io = ei * 6
    checkStringIndex(entInts[io]!, sc, false, 'Pick')
    checkStringIndex(entInts[io + 1]!, sc, true, 'Pick')
    checkStringIndex(entInts[io + 2]!, sc, false, 'Pick')
    checkStringIndex(entInts[io + 3]!, sc, false, 'Pick')
    checkStringIndex(entInts[io + 4]!, sc, true, 'Pick')
    checkStringIndex(entInts[io + 5]!, sc, true, 'Pick')
  }
  const tree = pc > 0 ? new Flatbush(pc, 16, Float32Array) : null
  for (let i = 0; i < pc; i += 1) {
    const o = i * 4
    if (partMeta[o]! >= ec) throw new Error('Pick binary part entity index out of bounds')
    checkStringIndex(partMeta[o + 1]!, sc, false, 'Pick')
    checkStringIndex(partMeta[o + 2]!, sc, false, 'Pick')
    tree!.add(partBbox[o]!, partBbox[o + 1]!, partBbox[o + 2]!, partBbox[o + 3]!)
  }
  tree?.finish()

  const scene: PickScene = {
    units: { name: '', to_meters: Number.isFinite(toMetersRaw) ? toMetersRaw : null },
    rtcX, rtcY, entityCount: ec, partCount: pc,
    entLenArea, entInts, entBbox, entPartStarts, partMeta, partBbox, partPtStarts, coords,
    strEnds, strBlob, strCache: new Array<string | undefined>(sc),
    tree, handleToEntity: new Map(),
  }
  scene.units.name = getStr(scene, unitsNameIdx)
  for (let ei = 0; ei < ec; ei += 1) {
    const h = getStr(scene, entInts[ei * 6]!)
    if (!scene.handleToEntity.has(h)) scene.handleToEntity.set(h, ei)
  }
  return scene
}

function materializeEntities(scene: PickScene, indices: number[], truncated: boolean): PickWireResult {
  const useFlat = indices.length > FLAT_THRESHOLD
  let totalFloats = 0
  if (useFlat) {
    for (let i = 0; i < indices.length; i += 1) {
      const ei = indices[i]!
      const p0 = scene.entPartStarts[ei]!
      const p1 = scene.entPartStarts[ei + 1]!
      for (let pi = p0; pi < p1; pi += 1) {
        if ((scene.partMeta[pi * 4 + 3]! & 2) !== 0) {
          totalFloats += (scene.partPtStarts[pi + 1]! - scene.partPtStarts[pi]!) * 2
        }
      }
    }
  }
  const packedCoords = useFlat && totalFloats > 0 ? new Float64Array(totalFloats) : null
  let cursor = 0
  const entities: WireEntity[] = new Array(indices.length)

  for (let i = 0; i < indices.length; i += 1) {
    const ei = indices[i]!
    const io = ei * 6
    const p0 = scene.entPartStarts[ei]!
    const p1 = scene.entPartStarts[ei + 1]!
    const parts: WirePart[] = new Array(p1 - p0)
    for (let pi = p0; pi < p1; pi += 1) {
      const mo = pi * 4
      const flags = scene.partMeta[mo + 3]!
      const ps = scene.partPtStarts[pi]!
      const pe = scene.partPtStarts[pi + 1]!
      const part: WirePart = {
        etype: getStr(scene, scene.partMeta[mo + 1]!),
        layer: getStr(scene, scene.partMeta[mo + 2]!),
        bbox: worldBoxOf(scene.partBbox, mo, scene.rtcX, scene.rtcY),
        points: [],
        closed: (flags & 1) !== 0,
      }
      if ((flags & 2) !== 0 && pe > ps) {
        if (packedCoords) {
          const len = (pe - ps) * 2
          part.fpOff = cursor
          part.fpLen = len
          for (let k = ps; k < pe; k += 1) {
            packedCoords[cursor++] = scene.rtcX + scene.coords[k * 2]!
            packedCoords[cursor++] = scene.rtcY + scene.coords[k * 2 + 1]!
          }
        } else {
          const pts: Vec[] = new Array(pe - ps)
          for (let k = ps; k < pe; k += 1) {
            pts[k - ps] = [scene.rtcX + scene.coords[k * 2]!, scene.rtcY + scene.coords[k * 2 + 1]!]
          }
          part.points = pts
        }
      }
      parts[pi - p0] = part
    }
    const spaceIdx = scene.entInts[io + 1]!
    const blockIdx = scene.entInts[io + 4]!
    const textIdx = scene.entInts[io + 5]!
    const ent: WireEntity = {
      handle_hex: getStr(scene, scene.entInts[io]!),
      etype: getStr(scene, scene.entInts[io + 2]!),
      layer: getStr(scene, scene.entInts[io + 3]!),
      bbox: worldBoxOf(scene.entBbox, ei * 4, scene.rtcX, scene.rtcY),
      text: textIdx >= 0 ? getStr(scene, textIdx) : null,
      length: scene.entLenArea[ei * 2]!,
      area: scene.entLenArea[ei * 2 + 1]!,
      parts,
    }
    if (spaceIdx >= 0) ent.space = getStr(scene, spaceIdx)
    if (blockIdx >= 0) ent.block = getStr(scene, blockIdx)
    entities[i] = ent
  }
  return { units: scene.units, entities, truncated, packedCoords }
}

/** Re-attach zero-copy `Float64Array` subarray views after worker message transfer. */
export function attachPackedCoords(entities: WireEntity[], packedCoords: Float64Array | null): Entity[] {
  if (!packedCoords) return entities as Entity[]
  for (let i = 0; i < entities.length; i += 1) {
    const parts = entities[i]!.parts
    for (let j = 0; j < parts.length; j += 1) {
      const p = parts[j]!
      if (p.fpOff !== undefined && p.fpLen !== undefined) {
        (p as Part).flatPoints = packedCoords.subarray(p.fpOff, p.fpOff + p.fpLen)
        delete p.fpOff
        delete p.fpLen
      }
    }
  }
  return entities as Entity[]
}

/** Pick the single smallest visible object touching `area` (excluding optional handles). */
export function queryPickPoint(
  scene: PickScene,
  area: Box,
  hidden: ReadonlySet<string>,
  exclude?: ReadonlySet<string>,
): PickWireResult {
  if (!scene.tree) return { units: scene.units, entities: [], truncated: false, packedCoords: null }
  const rx0 = area[0] - scene.rtcX
  const ry0 = area[1] - scene.rtcY
  const rx1 = area[2] - scene.rtcX
  const ry1 = area[3] - scene.rtcY
  const hits = scene.tree.search(rx0 - searchPad(rx0), ry0 - searchPad(ry0), rx1 + searchPad(rx1), ry1 + searchPad(ry1))
  let bestIdx = -1
  let bestSize = Infinity
  const seen = new Set<number>()
  for (let i = 0; i < hits.length; i += 1) {
    const pi = hits[i]!
    const ei = scene.partMeta[pi * 4]!
    if (seen.has(ei)) continue
    if (hidden.has(getStr(scene, scene.partMeta[pi * 4 + 2]!))) continue
    if (exclude?.has(getStr(scene, scene.entInts[ei * 6]!))) continue
    if (!partIntersectsRtc(scene, pi, rx0, ry0, rx1, ry1)) continue
    seen.add(ei)
    const size = boxSize(worldBoxOf(scene.entBbox, ei * 4, scene.rtcX, scene.rtcY))
    if (size < bestSize) { bestSize = size; bestIdx = ei }
  }
  return bestIdx >= 0 ? materializeEntities(scene, [bestIdx], false) : { units: scene.units, entities: [], truncated: false, packedCoords: null }
}

/** Pick visible objects inside (`!crossing`) or touching (`crossing`) `box`, capped at `limit`. */
export function queryPickArea(
  scene: PickScene,
  box: Box,
  crossing: boolean,
  hidden: ReadonlySet<string>,
  limit = 100_000,
): PickWireResult {
  if (!scene.tree) return { units: scene.units, entities: [], truncated: false, packedCoords: null }
  const rx0 = box[0] - scene.rtcX
  const ry0 = box[1] - scene.rtcY
  const rx1 = box[2] - scene.rtcX
  const ry1 = box[3] - scene.rtcY
  const hits = scene.tree.search(rx0 - searchPad(rx0), ry0 - searchPad(ry0), rx1 + searchPad(rx1), ry1 + searchPad(ry1))
  const seen = new Set<number>()
  const matched: number[] = []
  let truncated = false
  for (let i = 0; i < hits.length; i += 1) {
    const pi = hits[i]!
    const ei = scene.partMeta[pi * 4]!
    if (seen.has(ei)) continue
    seen.add(ei)
    const ebox = worldBoxOf(scene.entBbox, ei * 4, scene.rtcX, scene.rtcY)
    if (!overlaps(box, ebox)) continue
    const p0 = scene.entPartStarts[ei]!
    const p1 = scene.entPartStarts[ei + 1]!
    let ok = false
    if (crossing) {
      for (let k = p0; k < p1; k += 1) {
        if (!hidden.has(getStr(scene, scene.partMeta[k * 4 + 2]!)) && partIntersectsRtc(scene, k, rx0, ry0, rx1, ry1)) { ok = true; break }
      }
    } else {
      let seenVisible = false
      ok = true
      for (let k = p0; k < p1; k += 1) {
        if (hidden.has(getStr(scene, scene.partMeta[k * 4 + 2]!))) continue
        seenVisible = true
        if (!contains(box, worldBoxOf(scene.partBbox, k * 4, scene.rtcX, scene.rtcY))) { ok = false; break }
      }
      ok = ok && seenVisible
    }
    if (!ok) continue
    if (matched.length === limit) { truncated = true; break }
    matched.push(ei)
  }
  matched.sort((a, b) => a - b)
  return materializeEntities(scene, matched, truncated)
}

/** Look up grouped objects by handle in requested order. */
export function queryPickHandles(scene: PickScene, handles: readonly string[]): PickWireResult {
  const indices: number[] = []
  for (let i = 0; i < handles.length; i += 1) {
    const idx = scene.handleToEntity.get(handles[i]!)
    if (idx !== undefined) indices.push(idx)
  }
  return materializeEntities(scene, indices, false)
}
