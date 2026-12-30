import type { Vec } from '../../shared/types.ts'
import { checkStringIndex, validateCsrStarts, validateStringEnds } from './binaryValidation.ts'
import type { Instances, Room, Rooms } from './types.ts'

const INSTANCES_MAGIC = 0x534e4943 // "CINS" little-endian
const ROOMS_MAGIC = 0x534d5243 // "CRMS" little-endian
const BINARY_VERSION = 1
const INSTANCES_HEADER_BYTES = 32
const ROOMS_HEADER_BYTES = 48
const decoder = new TextDecoder('utf-8', { fatal: true })

function makeStringReader(strEnds: Uint32Array, strBlob: Uint8Array, label: string) {
  validateStringEnds(strEnds, strBlob.byteLength, label)
  const cache = new Array<string | undefined>(strEnds.length)
  return (idx: number): string => {
    checkStringIndex(idx, strEnds.length, false, label)
    const cached = cache[idx]
    if (cached !== undefined) return cached
    const start = idx === 0 ? 0 : strEnds[idx - 1]!
    const text = decoder.decode(strBlob.subarray(start, strEnds[idx]!))
    cache[idx] = text
    return text
  }
}

/** Decode an aligned `CINS` v1 binary buffer into `Instances`. */
export function decodeInstancesBinary(buffer: ArrayBuffer): Instances {
  if (buffer.byteLength < INSTANCES_HEADER_BYTES) throw new Error('Instances binary truncated header')
  const dv = new DataView(buffer)
  if (dv.getUint32(0, true) !== INSTANCES_MAGIC || dv.getUint32(4, true) !== BINARY_VERSION) {
    throw new Error('Unsupported instances binary header')
  }
  const total = dv.getUint32(8, true)
  const flags = dv.getUint32(12, true)
  const count = dv.getUint32(16, true)
  const pathItemCount = dv.getUint32(20, true)
  const sc = dv.getUint32(24, true)
  const blobLen = dv.getUint32(28, true)

  const metaOff = INSTANCES_HEADER_BYTES
  const bboxOff = metaOff + count * 20
  const pstartsOff = bboxOff + count * 16
  const pstrsOff = pstartsOff + (count + 1) * 4
  const sendsOff = pstrsOff + pathItemCount * 4
  const blobOff = sendsOff + sc * 4
  if (blobOff + blobLen !== buffer.byteLength) {
    throw new Error(`Instances binary length mismatch: expected ${blobOff + blobLen}, got ${buffer.byteLength}`)
  }

  const meta = new Int32Array(buffer, metaOff, count * 5)
  const bboxes = new Float32Array(buffer, bboxOff, count * 4)
  const pathStarts = new Uint32Array(buffer, pstartsOff, count + 1)
  validateCsrStarts(pathStarts, count, pathItemCount, 'Instances')
  const pathStrs = new Uint32Array(buffer, pstrsOff, pathItemCount)
  const readStr = makeStringReader(new Uint32Array(buffer, sendsOff, sc), new Uint8Array(buffer, blobOff, blobLen), 'Instances')

  const instances: Instances['instances'] = new Array(count)
  for (let i = 0; i < count; i += 1) {
    const mo = i * 5
    const bo = i * 4
    const layerIdx = meta[mo + 3]!
    checkStringIndex(layerIdx, sc, true, 'Instances')
    const hasBbox = meta[mo + 4]! !== 0
    const ps = pathStarts[i]!
    const pe = pathStarts[i + 1]!
    const item: Instances['instances'][number] = {
      handle_hex: readStr(meta[mo]!),
      block_name: readStr(meta[mo + 1]!),
      canonical_block: readStr(meta[mo + 2]!),
      bbox: hasBbox ? [bboxes[bo]!, bboxes[bo + 1]!, bboxes[bo + 2]!, bboxes[bo + 3]!] : null,
    }
    if (layerIdx >= 0) item.layer = readStr(layerIdx)
    if (pe > ps) {
      const path: string[] = new Array(pe - ps)
      for (let k = ps; k < pe; k += 1) path[k - ps] = readStr(pathStrs[k]!)
      item.insert_handle_path = path
    }
    instances[i] = item
  }
  return (flags & 1) !== 0 ? { total, truncated: true, instances } : { total, instances }
}

/** Decode an aligned `CRMS` v1 binary buffer into `Rooms`. */
export function decodeRoomsBinary(buffer: ArrayBuffer): Rooms {
  if (buffer.byteLength < ROOMS_HEADER_BYTES) throw new Error('Rooms binary truncated header')
  const dv = new DataView(buffer)
  if (dv.getUint32(0, true) !== ROOMS_MAGIC || dv.getUint32(4, true) !== BINARY_VERSION) {
    throw new Error('Unsupported rooms binary header')
  }
  const rc = dv.getUint32(8, true)
  const ptc = dv.getUint32(12, true)
  const sc = dv.getUint32(16, true)
  const blobLen = dv.getUint32(20, true)
  const totalAreaRaw = dv.getFloat64(24, true)
  const rtcX = dv.getFloat64(32, true)
  const rtcY = dv.getFloat64(40, true)

  const areasOff = ROOMS_HEADER_BYTES
  const metaOff = areasOff + rc * 16
  const bboxOff = metaOff + rc * 8
  const pstartsOff = bboxOff + rc * 16
  const coordsOff = pstartsOff + (rc + 1) * 4
  const sendsOff = coordsOff + ptc * 8
  const blobOff = sendsOff + sc * 4
  if (blobOff + blobLen !== buffer.byteLength) {
    throw new Error(`Rooms binary length mismatch: expected ${blobOff + blobLen}, got ${buffer.byteLength}`)
  }

  const areas = new Float64Array(buffer, areasOff, rc * 2)
  const meta = new Int32Array(buffer, metaOff, rc * 2)
  const bboxes = new Float32Array(buffer, bboxOff, rc * 4)
  const ptStarts = new Uint32Array(buffer, pstartsOff, rc + 1)
  validateCsrStarts(ptStarts, rc, ptc, 'Rooms')
  const coords = new Float32Array(buffer, coordsOff, ptc * 2)
  const readStr = makeStringReader(new Uint32Array(buffer, sendsOff, sc), new Uint8Array(buffer, blobOff, blobLen), 'Rooms')

  const rooms: Room[] = new Array(rc)
  for (let i = 0; i < rc; i += 1) {
    const areaM2 = areas[i * 2]!
    const areaCad = areas[i * 2 + 1]!
    const nameIdx = meta[i * 2 + 1]!
    checkStringIndex(nameIdx, sc, true, 'Rooms')
    const bo = i * 4
    const ps = ptStarts[i]!
    const pe = ptStarts[i + 1]!
    const vertices: Vec[] = new Array(pe - ps)
    for (let k = ps; k < pe; k += 1) {
      vertices[k - ps] = [rtcX + coords[k * 2]!, rtcY + coords[k * 2 + 1]!]
    }
    rooms[i] = {
      id: meta[i * 2]!,
      name: nameIdx >= 0 ? readStr(nameIdx) : null,
      area_m2: Number.isFinite(areaM2) ? areaM2 : null,
      area_cad: areaCad,
      bbox: [rtcX + bboxes[bo]!, rtcY + bboxes[bo + 1]!, rtcX + bboxes[bo + 2]!, rtcY + bboxes[bo + 3]!],
      vertices,
    }
  }
  return { rooms, rooms_total_area_m2: Number.isFinite(totalAreaRaw) ? totalAreaRaw : null }
}
