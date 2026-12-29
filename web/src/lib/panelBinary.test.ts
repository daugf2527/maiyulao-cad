import assert from 'node:assert/strict'
import { test } from 'node:test'
import { decodeInstancesBinary, decodeRoomsBinary } from './panelBinary.ts'

function strTable(strings: string[]) {
  const enc = new TextEncoder()
  const ends: number[] = []
  const chunks: Uint8Array[] = []
  let len = 0
  for (const s of strings) {
    const b = enc.encode(s)
    chunks.push(b)
    len += b.byteLength
    ends.push(len)
  }
  return { ends, chunks, len }
}

test('decodeInstancesBinary round-trips CINS v1 with optional layer, bbox, and path', () => {
  const st = strTable(['A1', 'BLK', 'L1', 'P0', 'B2'])
  const blobOff = 32 + 40 + 32 + 12 + 8 + st.ends.length * 4
  const buf = new ArrayBuffer(blobOff + st.len)
  const dv = new DataView(buf)
  dv.setUint32(0, 0x534e4943, true); dv.setUint32(4, 1, true); dv.setUint32(8, 2, true); dv.setUint32(12, 1, true)
  dv.setUint32(16, 2, true); dv.setUint32(20, 2, true); dv.setUint32(24, st.ends.length, true); dv.setUint32(28, st.len, true)
  // Item 0: A1, BLK, BLK, L1, has_bbox=1
  ;[0, 1, 1, 2, 1, 4, 1, 1, -1, 0].forEach((v, i) => dv.setInt32(32 + i * 4, v, true))
  ;[1, 2, 3, 4, 0, 0, 0, 0].forEach((v, i) => dv.setFloat32(72 + i * 4, v, true))
  ;[0, 2, 2].forEach((v, i) => dv.setUint32(104 + i * 4, v, true))
  ;[3, 0].forEach((v, i) => dv.setUint32(116 + i * 4, v, true))
  st.ends.forEach((v, i) => dv.setUint32(124 + i * 4, v, true))
  const out = new Uint8Array(buf, blobOff, st.len)
  let off = 0
  for (const ch of st.chunks) { out.set(ch, off); off += ch.byteLength }

  const decoded = decodeInstancesBinary(buf)
  assert.equal(decoded.total, 2)
  assert.equal(decoded.truncated, true)
  assert.deepEqual(decoded.instances, [
    { handle_hex: 'A1', block_name: 'BLK', canonical_block: 'BLK', layer: 'L1', bbox: [1, 2, 3, 4], insert_handle_path: ['P0', 'A1'] },
    { handle_hex: 'B2', block_name: 'BLK', canonical_block: 'BLK', bbox: null },
  ])
})

test('decodeRoomsBinary round-trips CRMS v1 with RTC coordinates and nullable areas', () => {
  const st = strTable(['Lobby'])
  const rtcX = 7.5; const rtcY = 11.25
  const blobOff = 48 + 32 + 16 + 32 + 12 + 24 + st.ends.length * 4
  const buf = new ArrayBuffer(blobOff + st.len)
  const dv = new DataView(buf)
  dv.setUint32(0, 0x534d5243, true); dv.setUint32(4, 1, true); dv.setUint32(8, 2, true); dv.setUint32(12, 3, true)
  dv.setUint32(16, st.ends.length, true); dv.setUint32(20, st.len, true)
  dv.setFloat64(24, 12.5, true); dv.setFloat64(32, rtcX, true); dv.setFloat64(40, rtcY, true)
  ;[12.5, 12500000, NaN, 4].forEach((v, i) => dv.setFloat64(48 + i * 8, v, true))
  ;[7, 0, 8, -1].forEach((v, i) => dv.setInt32(80 + i * 4, v, true))
  ;[10 - rtcX, 20 - rtcY, 15 - rtcX, 22.5 - rtcY, -rtcX, -rtcY, 2 - rtcX, 2 - rtcY].forEach((v, i) => dv.setFloat32(96 + i * 4, v, true))
  ;[0, 3, 3].forEach((v, i) => dv.setUint32(128 + i * 4, v, true))
  ;[10 - rtcX, 20 - rtcY, 15 - rtcX, 20 - rtcY, 15 - rtcX, 22.5 - rtcY].forEach((v, i) => dv.setFloat32(140 + i * 4, v, true))
  st.ends.forEach((v, i) => dv.setUint32(164 + i * 4, v, true))
  new Uint8Array(buf, blobOff, st.len).set(st.chunks[0]!)

  const decoded = decodeRoomsBinary(buf)
  assert.equal(decoded.rooms_total_area_m2, 12.5)
  assert.equal(decoded.rooms.length, 2)
  assert.equal(decoded.rooms[0]!.name, 'Lobby')
  assert.equal(decoded.rooms[0]!.area_m2, 12.5)
  assert.deepEqual(decoded.rooms[0]!.vertices, [[10, 20], [15, 20], [15, 22.5]])
  assert.equal(decoded.rooms[1]!.name, null)
  assert.equal(decoded.rooms[1]!.area_m2, null)
  assert.deepEqual(decoded.rooms[1]!.bbox, [0, 0, 2, 2])
})

test('panelBinary rejects out-of-bounds string offsets and CSR slices', () => {
  const st = strTable(['A1', 'BLK'])
  const blobOff = 32 + 20 + 16 + 8 + 0 + st.ends.length * 4
  const buf = new ArrayBuffer(blobOff + st.len)
  const dv = new DataView(buf)
  dv.setUint32(0, 0x534e4943, true); dv.setUint32(4, 1, true); dv.setUint32(8, 1, true); dv.setUint32(12, 0, true)
  dv.setUint32(16, 1, true); dv.setUint32(20, 0, true); dv.setUint32(24, st.ends.length, true); dv.setUint32(28, st.len, true)
  ;[0, 1, 1, 99, 0].forEach((v, i) => dv.setInt32(32 + i * 4, v, true))
  ;[0, 0].forEach((v, i) => dv.setUint32(68 + i * 4, v, true))
  st.ends.forEach((v, i) => dv.setUint32(76 + i * 4, v, true))
  assert.throws(() => decodeInstancesBinary(buf), /out of bounds/)

  const badStarts = buf.slice(0)
  const dv2 = new DataView(badStarts)
  dv2.setInt32(32 + 12, -1, true)
  dv2.setUint32(68 + 4, 99, true)
  assert.throws(() => decodeInstancesBinary(badStarts), /out of bounds/)
})
