import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Entity } from '../../../../shared/types.ts'
import { chunksOf, sameChunk } from './shape.ts'

const line = (id: number, points = 2): Entity => ({
  handle_hex: id.toString(16), etype: 'LINE', layer: '0', bbox: [0, 0, 1, 1], text: null, length: 1, area: 0,
  parts: [{ etype: 'LINE', layer: '0', bbox: [0, 0, 1, 1], points: Array.from({ length: points }, () => [0, 0]), closed: false }],
})
const many = Array.from({ length: 4500 }, (_, i) => line(i))

test('adding to a big selection only changes the last chunk', () => {
  const [before, after] = [chunksOf(many), chunksOf([...many, line(9999)])]
  assert.equal(before.length, 3)
  assert.deepEqual(after.map((chunk, i) => sameChunk(chunk, before[i]!)), [true, true, false])
})

test('after very many points, the rest is shown as boxes', () => {
  assert.deepEqual(chunksOf(many.map((_, i) => line(i, 120))).map(({ boxes }) => boxes), [false, true, true])
})
