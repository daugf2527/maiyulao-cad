import assert from 'node:assert/strict'
import { test } from 'node:test'
import { edgeIndexOf } from './edgeIndex.ts'
import { regionFinder } from './region.ts'
import { packSnapBinary, packedToSnapGeometry } from './snapPacked.ts'

function encodeSampleSnap(): ArrayBuffer {
  const te = new TextEncoder()
  const layer0 = te.encode('墙体')
  const h0 = te.encode('1A')
  const e0 = te.encode('LWPOLYLINE')
  const stringsLen = layer0.length + h0.length + e0.length
  const strOff = 32 + 4 + 8
  const afterStr = strOff + stringsLen
  const segCoordsOff = afterStr + ((8 - (afterStr % 8)) % 8)
  const segMetaOff = segCoordsOff + 32
  const arcCoordsOff = segMetaOff + 8
  const arcMetaOff = arcCoordsOff + 40
  const endCoordsOff = arcMetaOff + 8
  const endMetaOff = endCoordsOff + 16
  const total = endMetaOff + 8
  const buf = new ArrayBuffer(total)
  const dv = new DataView(buf)
  const u8 = new Uint8Array(buf)
  dv.setUint32(0, 0x50414e53, true)
  dv.setUint32(4, 1, true)
  dv.setUint32(8, 1, true) // layers
  dv.setUint32(12, 1, true) // objects
  dv.setUint32(16, 1, true) // segs
  dv.setUint32(20, 1, true) // arcs
  dv.setUint32(24, 1, true) // ends
  dv.setUint32(28, stringsLen, true)
  dv.setUint32(32, layer0.length, true)
  dv.setUint16(36, h0.length, true)
  dv.setUint16(38, e0.length, true)
  dv.setUint8(40, 1) // closed
  u8.set(layer0, strOff)
  u8.set(h0, strOff + layer0.length)
  u8.set(e0, strOff + layer0.length + h0.length)
  // seg (0,0)-(10,0)
  const sc = new Float64Array(buf, segCoordsOff, 4)
  sc.set([0, 0, 10, 0])
  new Uint32Array(buf, segMetaOff, 2).set([0, 0])
  // arc center=(10,5), r=5, start=-pi/2, sweep=pi
  const ac = new Float64Array(buf, arcCoordsOff, 5)
  ac.set([10, 5, 5, -Math.PI / 2, Math.PI])
  new Uint32Array(buf, arcMetaOff, 2).set([0, 0])
  // end (50,50)
  new Float64Array(buf, endCoordsOff, 2).set([50, 50])
  new Uint32Array(buf, endMetaOff, 2).set([0, 0])
  return buf
}

test('packedToSnapGeometry serves Flatbush spatial queries and lazy edges zero-copy', () => {
  const geom = packedToSnapGeometry(packSnapBinary(encodeSampleSnap()))
  assert.deepEqual(geom.layers, ['墙体'])
  assert.equal(geom.objects[0]?.handle_hex, '1A')
  assert.equal(geom.objects[0]?.etype, 'LWPOLYLINE')
  const idx = edgeIndexOf(geom)
  assert.equal(idx.edgesIn([-1, -1, 4, 1]).length, 1)
  assert.equal(idx.edgesIn([100, 100, 200, 200]).length, 0)
  assert.equal(idx.endsIn([49, 49, 51, 51]).length, 1)
  assert.equal(idx.edgesOf(0).length, 2)
  assert.equal(geom.edges.length, 2)
  assert.equal(geom.ends.length, 1)
})

function encodeSquareSnap(): ArrayBuffer {
  const te = new TextEncoder()
  const layer0 = te.encode('0')
  const h0 = te.encode('S1')
  const e0 = te.encode('LWPOLYLINE')
  const stringsLen = layer0.length + h0.length + e0.length
  const strOff = 32 + 4 + 8
  const afterStr = strOff + stringsLen
  const segCoordsOff = afterStr + ((8 - (afterStr % 8)) % 8)
  const segMetaOff = segCoordsOff + 4 * 4 * 8
  const endCoordsOff = segMetaOff + 4 * 2 * 4
  const total = endCoordsOff
  const buf = new ArrayBuffer(total)
  const dv = new DataView(buf)
  const u8 = new Uint8Array(buf)
  dv.setUint32(0, 0x50414e53, true)
  dv.setUint32(4, 1, true)
  dv.setUint32(8, 1, true)
  dv.setUint32(12, 1, true)
  dv.setUint32(16, 4, true)
  dv.setUint32(20, 0, true)
  dv.setUint32(24, 0, true)
  dv.setUint32(28, stringsLen, true)
  dv.setUint32(32, layer0.length, true)
  dv.setUint16(36, h0.length, true)
  dv.setUint16(38, e0.length, true)
  dv.setUint8(40, 1)
  u8.set(layer0, strOff)
  u8.set(h0, strOff + layer0.length)
  u8.set(e0, strOff + layer0.length + h0.length)
  new Float64Array(buf, segCoordsOff, 16).set([
    0, 0, 10, 0,
    10, 0, 10, 10,
    10, 10, 0, 10,
    0, 10, 0, 0,
  ])
  new Uint32Array(buf, segMetaOff, 8).set([0, 0, 0, 0, 0, 0, 0, 0])
  return buf
}

test('packed EdgeIndex preserves edge identity so regionFinder closes loops without busy loops', () => {
  const geom = packedToSnapGeometry(packSnapBinary(encodeSquareSnap()))
  const idx = edgeIndexOf(geom)
  const first = idx.edgesIn([0, 0, 10, 10])
  const second = idx.edgesIn([0, 0, 10, 10])
  assert.equal(first[0], second[0])
  const finder = regionFinder(idx, { hidden: new Set(), gone: new Set() })
  const found = finder({ x: 5, y: 5 })
  assert.ok(found && found !== 'busy')
  assert.equal(found.outer.edges.length, 4)
  assert.equal(Math.abs(found.outer.area), 100)
})
