import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Edge, SnapGeometry } from '../../shared/types.ts'
import { ApiError } from './api.ts'
import { edgeIndexOf } from './edgeIndex.ts'
import { isArc } from './edges.ts'
import { decodeSnapBinary } from './snapBinary.ts'

type RawEdge = Edge & { layer: number; owner: number }

const HEADER_BYTES = 32
const MAGIC_SNAP = 0x50414e53
const utf8 = new TextEncoder()

function encodeSnapBinary(
  layers: string[],
  objects: SnapGeometry['objects'],
  segs: (Extract<Edge, { a: unknown }> & { layer: number; owner: number })[],
  arcs: (Extract<Edge, { sweep: number }> & { layer: number; owner: number })[],
  ends: SnapGeometry['ends'],
  options?: { magic?: number; version?: number; extraPadStrings?: number },
): ArrayBuffer {
  const layerBytes = layers.map((name) => utf8.encode(name))
  const objBytes = objects.map((obj) => ({
    handle: utf8.encode(obj.handle_hex),
    etype: utf8.encode(obj.etype),
    closed: obj.closed ? 1 : 0,
  }))
  const stringsLen =
    layerBytes.reduce((sum, b) => sum + b.byteLength, 0) +
    objBytes.reduce((sum, o) => sum + o.handle.byteLength + o.etype.byteLength, 0) +
    (options?.extraPadStrings ?? 0)

  const layerLensOff = HEADER_BYTES
  const objRecsOff = layerLensOff + layers.length * 4
  const stringsOff = objRecsOff + objects.length * 8
  const afterStrings = stringsOff + stringsLen
  const coordsOff = afterStrings + ((8 - (afterStrings % 8)) % 8)
  const segCoordsOff = coordsOff
  const segMetaOff = segCoordsOff + segs.length * 32
  const arcCoordsOff = segMetaOff + segs.length * 8
  const arcMetaOff = arcCoordsOff + arcs.length * 40
  const endCoordsOff = arcMetaOff + arcs.length * 8
  const endMetaOff = endCoordsOff + ends.length * 16
  const totalBytes = endMetaOff + ends.length * 8

  const buf = new ArrayBuffer(totalBytes)
  const view = new DataView(buf)
  const u8 = new Uint8Array(buf)

  view.setUint32(0, options?.magic ?? MAGIC_SNAP, true)
  view.setUint32(4, options?.version ?? 1, true)
  view.setUint32(8, layers.length, true)
  view.setUint32(12, objects.length, true)
  view.setUint32(16, segs.length, true)
  view.setUint32(20, arcs.length, true)
  view.setUint32(24, ends.length, true)
  view.setUint32(28, stringsLen, true)

  let strCursor = stringsOff
  layerBytes.forEach((bytes, i) => {
    view.setUint32(layerLensOff + i * 4, bytes.byteLength, true)
    u8.set(bytes, strCursor)
    strCursor += bytes.byteLength
  })
  objBytes.forEach((obj, i) => {
    const rec = objRecsOff + i * 8
    view.setUint16(rec, obj.handle.byteLength, true)
    view.setUint16(rec + 2, obj.etype.byteLength, true)
    view.setUint8(rec + 4, obj.closed)
    u8.set(obj.handle, strCursor)
    strCursor += obj.handle.byteLength
    u8.set(obj.etype, strCursor)
    strCursor += obj.etype.byteLength
  })

  const segCoords = new Float64Array(buf, segCoordsOff, segs.length * 4)
  const segMeta = new Uint32Array(buf, segMetaOff, segs.length * 2)
  segs.forEach((s, i) => {
    segCoords.set([s.a[0], s.a[1], s.b[0], s.b[1]], i * 4)
    segMeta.set([s.layer, s.owner], i * 2)
  })

  const arcCoords = new Float64Array(buf, arcCoordsOff, arcs.length * 5)
  const arcMeta = new Uint32Array(buf, arcMetaOff, arcs.length * 2)
  arcs.forEach((a, i) => {
    arcCoords.set([a.center[0], a.center[1], a.radius, a.start, a.sweep], i * 5)
    arcMeta.set([a.layer, a.owner], i * 2)
  })

  const endCoords = new Float64Array(buf, endCoordsOff, ends.length * 2)
  const endMeta = new Uint32Array(buf, endMetaOff, ends.length * 2)
  ends.forEach((e, i) => {
    endCoords.set([e.at[0], e.at[1]], i * 2)
    endMeta.set([e.layer, e.owner], i * 2)
  })
  return buf
}

function assertBadSnap(fn: () => unknown) {
  assert.throws(fn, (err: unknown) => err instanceof ApiError && err.code === 'BAD_SNAP')
}

test('decodes an empty snap buffer', () => {
  const buf = encodeSnapBinary([], [], [], [], [])
  assert.equal(buf.byteLength, HEADER_BYTES)
  assert.deepEqual(decodeSnapBinary(buf), { layers: [], objects: [], edges: [], ends: [] })
})

test('decodes lines, arcs, closed mixed polylines, ends, and UTF-8 Chinese layers with odd-layer alignment', () => {
  // 3 layers (odd count => 12 bytes) + UTF-8 Chinese names force 8-byte alignment padding after stringsBlob.
  const layers = ['0', '墙体-轴线', '门窗标注']
  const objects: SnapGeometry['objects'] = [
    { handle_hex: '1A', etype: 'LINE', closed: false },
    { handle_hex: '2B', etype: 'LWPOLYLINE', closed: true },
    { handle_hex: '3C', etype: 'CIRCLE', closed: true },
    { handle_hex: '4D', etype: 'SPLINE', closed: false },
  ]
  const segs = [
    { a: [0, 0] as [number, number], b: [10, 0] as [number, number], layer: 0, owner: 0 },
    { a: [0, 0] as [number, number], b: [10, 0] as [number, number], layer: 1, owner: 1 },
    { a: [10, 10] as [number, number], b: [0, 10] as [number, number], layer: 1, owner: 1 },
    { a: [0, 10] as [number, number], b: [0, 0] as [number, number], layer: 1, owner: 1 },
  ]
  const arcs = [
    { center: [10, 5] as [number, number], radius: 5, start: -Math.PI / 2, sweep: Math.PI, layer: 1, owner: 1 },
    { center: [50, 50] as [number, number], radius: 12.5, start: 0, sweep: 2 * Math.PI, layer: 2, owner: 2 },
  ]
  const ends: SnapGeometry['ends'] = [
    { at: [-5, -5], layer: 2, owner: 3 },
    { at: [25, 15], layer: 2, owner: 3 },
  ]

  const buf = encodeSnapBinary(layers, objects, segs, arcs, ends)
  const snap = decodeSnapBinary(buf)

  assert.deepEqual(snap.layers, layers)
  assert.deepEqual(snap.objects, objects)
  assert.deepEqual(snap.ends, ends)

  // Verify each object's edges are grouped contiguously and the mixed polyline preserves seg -> arc -> seg -> seg order.
  const index = edgeIndexOf(snap)
  const polyEdges = index.edgesOf(1) as RawEdge[]
  assert.equal(polyEdges.length, 4)
  assert.deepEqual(polyEdges.map((edge) => isArc(edge)), [false, true, false, false])
  assert.deepEqual(index.edgesOf(0), [segs[0]])
  assert.deepEqual(index.edgesOf(2), [arcs[1]])

  // Open polyline starting with an arc: arc -> seg -> arc
  const arcFirst = decodeSnapBinary(
    encodeSnapBinary(
      ['0'],
      [{ handle_hex: '5E', etype: 'LWPOLYLINE', closed: false }],
      [{ a: [10, 5], b: [20, 5], layer: 0, owner: 0 }],
      [
        { center: [5, 5], radius: 5, start: Math.PI, sweep: -Math.PI, layer: 0, owner: 0 },
        { center: [25, 5], radius: 5, start: Math.PI, sweep: Math.PI, layer: 0, owner: 0 },
      ],
      [],
    ),
  )
  assert.deepEqual(arcFirst.edges.map((edge) => isArc(edge)), [true, false, true])
})

test('rejects invalid magic, version, truncation, extra bytes, bad indices, NaN, and bad UTF-8', () => {
  const valid = encodeSnapBinary(
    ['0'],
    [{ handle_hex: '1F', etype: 'LINE', closed: false }],
    [{ a: [0, 0], b: [1, 1], layer: 0, owner: 0 }],
    [],
    [],
  )

  assertBadSnap(() => decodeSnapBinary(new ArrayBuffer(0)))
  assertBadSnap(() => decodeSnapBinary(valid.slice(0, 16)))
  assertBadSnap(() => decodeSnapBinary(valid.slice(0, -1)))
  assertBadSnap(() => decodeSnapBinary(encodeSnapBinary(['0'], [], [], [], [], { magic: 0x12345678 })))
  assertBadSnap(() => decodeSnapBinary(encodeSnapBinary(['0'], [], [], [], [], { version: 2 })))
  assertBadSnap(() => decodeSnapBinary(encodeSnapBinary(['0'], [], [], [], [], { extraPadStrings: 2 })))

  const oversized = new ArrayBuffer(valid.byteLength + 8)
  new Uint8Array(oversized).set(new Uint8Array(valid))
  assertBadSnap(() => decodeSnapBinary(oversized))

  const badLayerIndex = encodeSnapBinary(
    ['0'],
    [{ handle_hex: '1F', etype: 'LINE', closed: false }],
    [{ a: [0, 0], b: [1, 1], layer: 1, owner: 0 }],
    [],
    [],
  )
  assertBadSnap(() => decodeSnapBinary(badLayerIndex))

  const badOwnerIndex = encodeSnapBinary(
    ['0'],
    [{ handle_hex: '1F', etype: 'LINE', closed: false }],
    [{ a: [0, 0], b: [1, 1], layer: 0, owner: 1 }],
    [],
    [],
  )
  assertBadSnap(() => decodeSnapBinary(badOwnerIndex))

  const nanCoord = encodeSnapBinary(
    ['0'],
    [{ handle_hex: '1F', etype: 'LINE', closed: false }],
    [{ a: [Number.NaN, 0], b: [1, 1], layer: 0, owner: 0 }],
    [],
    [],
  )
  assertBadSnap(() => decodeSnapBinary(nanCoord))

  const badUtf8 = encodeSnapBinary(['A'], [], [], [], [])
  new Uint8Array(badUtf8)[HEADER_BYTES + 4] = 0xff
  assertBadSnap(() => decodeSnapBinary(badUtf8))
})
