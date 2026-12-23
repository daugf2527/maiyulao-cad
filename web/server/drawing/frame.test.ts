import assert from 'node:assert/strict'
import { test } from 'node:test'
import { pictureBox } from './frame.ts'

// Scale and margins measured by matching circles in the CLI's SVG with the same circles from `query`.
const measured = [
  { name: 'mechanical_example', box: [0, 0, 110.86, 90.71], size: [1200, 982], scale: 9.793, left: 57.15 },
  { name: 'blocks_and_tables', box: [121.84, 162.36, 148.13, 178.83], size: [1200, 752], scale: 41.29, left: 57.29 },
  { name: 'sample_AC1018', box: [0, -566.17, 1852.19, 63.13], size: [1200, 408], scale: 0.58618, left: 57.14 },
] as const

for (const { name, box, size, scale, left } of measured) {
  test(`matches the CLI picture for ${name}`, () => {
    const frame = pictureBox([...box], size[0], size[1])
    const pxPerUnit = size[0] / (frame[2] - frame[0])
    assert.ok(Math.abs(pxPerUnit / scale - 1) < 0.001, `scale ${pxPerUnit}`)
    assert.ok(Math.abs((box[0] - frame[0]) * pxPerUnit - left) < 0.7, 'left margin')
    assert.ok(Math.abs(size[1] / (frame[3] - frame[1]) / pxPerUnit - 1) < 1e-9, 'same scale both ways')
  })
}

test('a flat drawing still gets a usable box', () => {
  const frame = pictureBox([0, 5, 100, 5], 1200, 8)
  assert.ok(frame.every(Number.isFinite))
  assert.ok(frame[3] > frame[1])
})
