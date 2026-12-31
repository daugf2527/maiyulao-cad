import assert from 'node:assert/strict'
import { test } from 'node:test'
import { overlaps } from '../../shared/box.ts'
import type { Box } from '../../shared/types.ts'
import { indexBoxes } from './boxIndex.ts'

test('finds the same items as checking every one', () => {
  let seed = 7
  const next = () => (seed = (seed * 16807) % 2147483647) / 2147483647
  const box = (size: number): Box => {
    const [x, y] = [next() * 1000 + 5e7, next() * 400 - 200]
    return [x, y, x + next() * size, y + next() * size]
  }
  const items = Array.from({ length: 3000 }, (_, id) => ({ id, box: box(id % 50 === 0 ? 900 : 6) }))
  const search = indexBoxes(items)
  const ids = (list: { id: number }[]) => list.map(({ id }) => id).sort((a, b) => a - b)
  for (let i = 0; i < 200; i += 1) {
    const area = box(40)
    assert.deepEqual(ids(search(area)), ids(items.filter((item) => overlaps(area, item.box))))
  }
})

test('works with nothing, one point, and a search outside the drawing', () => {
  assert.deepEqual(indexBoxes([])([0, 0, 1, 1]), [])
  const only = [{ box: [5, 5, 5, 5] as Box }]
  assert.equal(indexBoxes(only)([0, 0, 9, 9]).length, 1)
  assert.equal(indexBoxes(only)([6, 6, 9, 9]).length, 0)
})
