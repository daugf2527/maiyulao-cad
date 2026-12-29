import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Entity } from '../../shared/types.ts'
import { attachPackedCoords, decodePickBinary, queryPickArea, queryPickHandles, queryPickPoint } from './pickBinary.ts'

function encodePickFixture(unitsName: string, toMeters: number | null, entities: Entity[]): ArrayBuffer {
  const enc = new TextEncoder()
  const strMap = new Map<string, number>()
  const strEnds: number[] = []
  const chunks: Uint8Array[] = []
  let blobBytes = 0
  const intern = (s: string) => {
    const got = strMap.get(s)
    if (got !== undefined) return got
    const b = enc.encode(s)
    const idx = strEnds.length
    chunks.push(b)
    blobBytes += b.byteLength
    strEnds.push(blobBytes)
    strMap.set(s, idx)
    return idx
  }
  const unitsIdx = intern(unitsName)
  let minX = Infinity; let minY = Infinity; let maxX = -Infinity; let maxY = -Infinity
  let pc = 0; let ptc = 0
  for (const e of entities) {
    minX = Math.min(minX, e.bbox[0], e.bbox[2]); minY = Math.min(minY, e.bbox[1], e.bbox[3])
    maxX = Math.max(maxX, e.bbox[0], e.bbox[2]); maxY = Math.max(maxY, e.bbox[1], e.bbox[3])
    pc += e.parts.length
    for (const p of e.parts) ptc += p.points.length
  }
  const rtcX = Number.isFinite(minX) ? 0.5 * (minX + maxX) : 0
  const rtcY = Number.isFinite(minY) ? 0.5 * (minY + maxY) : 0
  const ec = entities.length
  const laOff = 56
  const intsOff = laOff + ec * 16
  const eboxOff = intsOff + ec * 24
  const epsOff = eboxOff + ec * 16
  const pmOff = epsOff + (ec + 1) * 4
  const pboxOff = pmOff + pc * 16
  const ppsOff = pboxOff + pc * 16
  const coordsOff = ppsOff + (pc + 1) * 4
  const sendsOff = coordsOff + ptc * 8

  const linework = new Set(['LINE', 'LWPOLYLINE', 'POLYLINE', 'ARC', 'CIRCLE', 'ELLIPSE', 'SPLINE'])
  const pre: { la: [number, number]; ints: number[]; eb: number[]; parts: { m: number[]; b: number[]; pts: number[][] }[] }[] = entities.map((e, ei) => ({
    la: [e.length, e.area],
    ints: [intern(e.handle_hex), e.space ? intern(e.space) : -1, intern(e.etype), intern(e.layer), e.block ? intern(e.block) : -1, e.text !== null ? intern(e.text) : -1],
    eb: [e.bbox[0] - rtcX, e.bbox[1] - rtcY, e.bbox[2] - rtcX, e.bbox[3] - rtcY],
    parts: e.parts.map((p) => ({
      m: [ei, intern(p.etype), intern(p.layer), (p.closed ? 1 : 0) | (linework.has(p.etype) ? 2 : 0)],
      b: [p.bbox[0] - rtcX, p.bbox[1] - rtcY, p.bbox[2] - rtcX, p.bbox[3] - rtcY],
      pts: p.points,
    })),
  }))

  const blobOff = sendsOff + strEnds.length * 4
  const buf = new ArrayBuffer(blobOff + blobBytes)
  const dv = new DataView(buf)
  dv.setUint32(0, 0x4b435043, true); dv.setUint32(4, 1, true); dv.setUint32(8, strEnds.length, true)
  dv.setUint32(12, ec, true); dv.setUint32(16, pc, true); dv.setUint32(20, ptc, true)
  dv.setUint32(24, unitsIdx, true); dv.setUint32(28, blobBytes, true)
  dv.setFloat64(32, toMeters ?? NaN, true); dv.setFloat64(40, rtcX, true); dv.setFloat64(48, rtcY, true)

  let cp = 0; let cpt = 0
  pre.forEach((e, ei) => {
    dv.setFloat64(laOff + ei * 16, e.la[0], true); dv.setFloat64(laOff + ei * 16 + 8, e.la[1], true)
    e.ints.forEach((v, k) => dv.setInt32(intsOff + ei * 24 + k * 4, v, true))
    e.eb.forEach((v, k) => dv.setFloat32(eboxOff + ei * 16 + k * 4, v, true))
    dv.setUint32(epsOff + ei * 4, cp, true)
    for (const p of e.parts) {
      p.m.forEach((v, k) => dv.setUint32(pmOff + cp * 16 + k * 4, v, true))
      p.b.forEach((v, k) => dv.setFloat32(pboxOff + cp * 16 + k * 4, v, true))
      dv.setUint32(ppsOff + cp * 4, cpt, true)
      for (const pt of p.pts) {
        dv.setFloat32(coordsOff + cpt * 8, pt[0]! - rtcX, true)
        dv.setFloat32(coordsOff + cpt * 8 + 4, pt[1]! - rtcY, true)
        cpt += 1
      }
      cp += 1
    }
  })
  dv.setUint32(epsOff + ec * 4, cp, true); dv.setUint32(ppsOff + pc * 4, cpt, true)
  strEnds.forEach((end, i) => dv.setUint32(sendsOff + i * 4, end, true))
  const out = new Uint8Array(buf, blobOff, blobBytes)
  let off = 0
  for (const ch of chunks) { out.set(ch, off); off += ch.byteLength }
  return buf
}

test('CPCK decodes point, crossing, window, hidden-layer, multi-viewport, and handle queries', () => {
  const entities: Entity[] = [
    {
      handle_hex: 'BIG', etype: 'LINE', layer: 'L1', bbox: [0, 0, 100, 100], text: null, length: 141, area: 0,
      parts: [{ etype: 'LINE', layer: 'L1', bbox: [0, 0, 100, 100], points: [[0, 0], [100, 100]], closed: false }],
    },
    {
      handle_hex: 'SMALL', space: 'Layout1:VP2', etype: 'LWPOLYLINE', layer: 'L2', bbox: [48, 48, 52, 52], text: null, length: 16, area: 16,
      parts: [{ etype: 'LWPOLYLINE', layer: 'L2', bbox: [48, 48, 52, 52], points: [[48, 48], [52, 48], [52, 52], [48, 52]], closed: true }],
    },
    {
      handle_hex: 'TXT', etype: 'TEXT', layer: 'HIDDEN', bbox: [49, 49, 51, 51], text: 'Hello', length: 0, area: 0,
      parts: [{ etype: 'TEXT', layer: 'HIDDEN', bbox: [49, 49, 51, 51], points: [], closed: false }],
    },
  ]
  const scene = decodePickBinary(encodePickFixture('Millimeters', 0.001, entities))
  assert.deepEqual(scene.units, { name: 'Millimeters', to_meters: 0.001 })

  const hit = queryPickPoint(scene, [49.5, 49.5, 50.5, 50.5], new Set(['HIDDEN']))
  assert.equal(hit.entities[0]?.handle_hex, 'BIG')
  const excluded = queryPickPoint(scene, [48.1, 48.1, 52.1, 52.1], new Set(), new Set(['TXT']))
  assert.equal(excluded.entities[0]?.handle_hex, 'SMALL')
  assert.equal(excluded.entities[0]?.space, 'Layout1:VP2')

  const win = queryPickArea(scene, [40, 40, 60, 60], false, new Set(['HIDDEN']))
  assert.deepEqual(win.entities.map((e) => e.handle_hex), ['SMALL'])
  const cross = queryPickArea(scene, [40, 40, 60, 60], true, new Set(['HIDDEN']))
  assert.deepEqual(cross.entities.map((e) => e.handle_hex), ['BIG', 'SMALL'])

  const byH = queryPickHandles(scene, ['TXT', 'MISSING', 'SMALL'])
  assert.deepEqual(byH.entities.map((e) => e.handle_hex), ['TXT', 'SMALL'])
})

test('CPCK switches to zero-tuple flatPoints Float64Array above 250 entities', () => {
  const entities: Entity[] = Array.from({ length: 260 }, (_, i) => ({
    handle_hex: `E${i}`, etype: 'LINE', layer: '0', bbox: [i, 0, i + 1, 1], text: null, length: 1, area: 0,
    parts: [{ etype: 'LINE', layer: '0', bbox: [i, 0, i + 1, 1], points: [[i, 0], [i + 1, 1]], closed: false }],
  }))
  const scene = decodePickBinary(encodePickFixture('Meters', 1, entities))
  const res = queryPickArea(scene, [-1, -1, 300, 2], false, new Set())
  assert.equal(res.entities.length, 260)
  assert.ok(res.packedCoords instanceof Float64Array)
  assert.equal(res.packedCoords.length, 260 * 4)
  const attached = attachPackedCoords(res.entities, res.packedCoords)
  assert.equal(attached[0]!.parts[0]!.points.length, 0)
  assert.equal(attached[0]!.parts[0]!.flatPoints?.length, 4)
  assert.equal(attached[259]!.parts[0]!.flatPoints?.[2], 260)
})

test('CPCK rejects non-monotonic string tables and out-of-bounds indices', () => {
  const buf = encodePickFixture('Meters', 1, [{
    handle_hex: 'H1', etype: 'LINE', layer: '0', bbox: [0, 0, 1, 1], text: null, length: 1, area: 0,
    parts: [{ etype: 'LINE', layer: '0', bbox: [0, 0, 1, 1], points: [[0, 0], [1, 1]], closed: false }],
  }])
  const badStr = buf.slice(0)
  new DataView(badStr).setInt32(56 + 16 + 0, 999, true) // bad handle string index
  assert.throws(() => decodePickBinary(badStr), /out of bounds/)

  const badCsr = buf.slice(0)
  new DataView(badCsr).setUint32(56 + 16 + 24 + 16 + 4, 99, true) // entPartStarts[1] > pc
  assert.throws(() => decodePickBinary(badCsr), /out of bounds/)
})
