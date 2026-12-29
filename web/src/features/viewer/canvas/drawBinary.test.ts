import assert from 'node:assert/strict'
import { test } from 'node:test'
import { decodeDrawBinary } from './drawBinary.ts'
import { compileBatchPath } from './drawBinaryTypes.ts'

function buildSampleCdrw(): ArrayBuffer {
  const layer = new TextEncoder().encode('0')
  const text = new TextEncoder().encode('你好')
  const strLen = layer.length + text.length
  const strPad = (4 - (strLen % 4)) % 4
  const total = 68 + strLen + strPad + 4 + 4 + 0 + 0 + 24 + (36 + 4 + 16) + 60
  const buf = new ArrayBuffer(total)
  const dv = new DataView(buf)
  const u8 = new Uint8Array(buf)
  dv.setUint32(0, 0x57524443, true) // CDRW
  dv.setUint32(4, 1, true)
  dv.setUint32(8, 800, true)
  dv.setUint32(12, 600, true)
  dv.setUint32(16, 2, true)
  dv.setUint32(20, 1, true)
  dv.setFloat64(24, 400, true)
  dv.setFloat64(32, 300, true)
  dv.setUint32(40, 1, true) // layers
  dv.setUint32(44, 0, true) // clips
  dv.setUint32(48, 1, true) // styles
  dv.setUint32(52, 1, true) // batches
  dv.setUint32(56, 1, true) // texts
  dv.setUint32(60, 0, true) // dashes
  dv.setUint32(64, strLen, true)

  let off = 68
  u8.set(layer, off); off += layer.length
  u8.set(text, off); off += text.length + strPad
  dv.setUint32(off, layer.length, true); off += 4
  dv.setUint32(off, strLen, true); off += 4
  // style
  dv.setUint32(off, 0xff0000ff, true)
  dv.setUint32(off + 4, 0, true)
  dv.setFloat32(off + 8, 0.95, true)
  dv.setUint32(off + 12, (1 << 0) | (1 << 3) | (1 << 4), true)
  off += 24
  // batch (open 2-pt line)
  dv.setUint32(off, 0, true)
  dv.setUint16(off + 4, 0, true)
  dv.setUint16(off + 6, 0, true)
  dv.setInt32(off + 8, -1, true)
  dv.setFloat32(off + 12, -10, true)
  dv.setFloat32(off + 16, -20, true)
  dv.setFloat32(off + 20, 30, true)
  dv.setFloat32(off + 24, 40, true)
  dv.setUint32(off + 28, 1, true)
  dv.setUint32(off + 32, 4, true)
  off += 36
  dv.setUint32(off, 2, true); off += 4
  dv.setFloat32(off, -10, true); dv.setFloat32(off + 4, -20, true)
  dv.setFloat32(off + 8, 30, true); dv.setFloat32(off + 12, 40, true)
  off += 16
  // text
  dv.setUint32(off, 0, true)
  dv.setUint16(off + 4, 0, true)
  dv.setUint16(off + 6, 1 | 4, true) // center + underline
  dv.setInt32(off + 8, -1, true)
  dv.setUint32(off + 12, 0xffffffff, true)
  dv.setFloat32(off + 16, 12, true)
  dv.setFloat32(off + 20, 24, true)
  dv.setFloat32(off + 24, 14, true)
  dv.setFloat32(off + 28, 28, true)
  dv.setFloat32(off + 32, 0, true)
  dv.setFloat32(off + 36, 12, true)
  dv.setFloat32(off + 40, 24, true)
  dv.setFloat32(off + 44, -16, true)
  dv.setFloat32(off + 48, 4, true)
  dv.setFloat32(off + 52, 40, true)
  dv.setFloat32(off + 56, 31, true)
  return buf
}

test('decodeDrawBinary parses CDRW v1 RTC batches, styles, and CJK text', () => {
  const scene = decodeDrawBinary(buildSampleCdrw(), 'dark')
  assert.equal(scene.width, 800)
  assert.equal(scene.height, 600)
  assert.equal(scene.rtcX, 400)
  assert.equal(scene.rtcY, 300)
  assert.deepEqual(scene.layers, ['0'])
  assert.equal(scene.styles[0]?.isWeight, true)
  assert.equal(scene.batches.length, 1)
  assert.equal(scene.batches[0]?.subpaths[0], 2)
  assert.equal(scene.texts.length, 1)
  assert.equal(scene.texts[0]?.text, '你好')
  assert.equal(scene.texts[0]?.align, 'center')
  assert.equal(scene.texts[0]?.underline, true)
  assert.equal(scene.texts[0]?.y1, 31)
})

test('decodeDrawBinary rejects bad magic and truncation', () => {
  assert.throws(() => decodeDrawBinary(new ArrayBuffer(16), 'light'))
  const bad = buildSampleCdrw()
  new DataView(bad).setUint32(0, 0x12345678, true)
  assert.throws(() => decodeDrawBinary(bad, 'dark'))
})

test('decodeDrawBinary handles interleaved layer and CJK text offsets', () => {
  const te = new TextEncoder()
  const l0 = te.encode('0')
  const t0 = te.encode('轴线')
  const l1 = te.encode('墙体')
  const strLen = l0.length + t0.length + l1.length
  const strPad = (4 - (strLen % 4)) % 4
  const total = 68 + strLen + strPad + 8 + 4 + 60
  const buf = new ArrayBuffer(total)
  const dv = new DataView(buf)
  const u8 = new Uint8Array(buf)
  dv.setUint32(0, 0x57524443, true)
  dv.setUint32(4, 1, true)
  dv.setUint32(8, 800, true)
  dv.setUint32(12, 600, true)
  dv.setUint32(16, 1, true)
  dv.setUint32(20, 1, true)
  dv.setUint32(40, 2, true)
  dv.setUint32(56, 1, true)
  dv.setUint32(64, strLen, true)
  let off = 68
  u8.set(l0, off); off += l0.length
  u8.set(t0, off); off += t0.length
  u8.set(l1, off); off += l1.length + strPad
  dv.setUint32(off, l0.length, true); off += 4
  dv.setUint32(off, strLen, true); off += 4
  dv.setUint32(off, l0.length + t0.length, true); off += 4
  dv.setInt32(off + 8, -1, true)
  dv.setUint32(off + 12, 0xffffffff, true)
  const scene = decodeDrawBinary(buf, 'dark')
  assert.deepEqual(scene.layers, ['0', '墙体'])
  assert.equal(scene.texts[0]?.text, '轴线')
})

test('decodeDrawBinary and compileBatchPath reject out-of-bounds style/layer/coords indices', () => {
  const te = new TextEncoder()
  const badBatch = buildSampleCdrw()
  const strLen = te.encode('0').length + te.encode('你好').length
  const batchOff = 68 + strLen + ((4 - (strLen % 4)) % 4) + 8 + 24
  new DataView(badBatch).setUint16(batchOff + 6, 9, true) // bad styleIdx
  assert.throws(() => decodeDrawBinary(badBatch, 'dark'), /styleIdx/)

  const badClip = buildSampleCdrw()
  new DataView(badClip).setInt32(batchOff + 8, 5, true) // bad clipIdx
  assert.throws(() => decodeDrawBinary(badClip, 'dark'), /clipIdx/)

  const fakePath2D = globalThis.Path2D
  globalThis.Path2D = class {
    moveTo() {}
    lineTo() {}
    arc() {}
    closePath() {}
  } as unknown as typeof Path2D
  try {
    assert.throws(
      () => compileBatchPath(new Uint32Array([2]), new Float32Array([0, 0])),
      /coords out of bounds/,
    )
    assert.throws(
      () => compileBatchPath(new Uint32Array([2 << 30]), new Float32Array([0, 0])),
      /coords out of bounds/,
    )
  } finally {
    globalThis.Path2D = fakePath2D
  }
})
