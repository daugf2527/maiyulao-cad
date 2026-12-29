import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Mark } from './focus.ts'
import { markPaths } from './markPaths.ts'

const same = (p: { x: number; y: number }) => p

test('draws every mark of a big takeoff row, with none left out', () => {
  const marks: Mark[] = Array.from({ length: 5000 }, (_, i) => ({ key: `${i}`, box: [i, 0, i + 1, 1], tone: 'accent' }))
  const paths = markPaths(marks, same)
  assert.equal(paths.length, 1)
  assert.equal(paths[0].count, 5000)
  assert.equal(paths[0].d.match(/M/g)?.length, 5000)
})

test('keeps marks that look different apart', () => {
  const marks: Mark[] = [
    { key: 'a', box: [0, 0, 1, 1], tone: 'accent' },
    { key: 'b', box: [0, 0, 1, 1], tone: 'warn', dashed: true },
    { key: 'c', box: [2, 2, 3, 3], tone: 'warn', dashed: true },
    { key: 'd', box: [2, 2, 3, 3], tone: 'warn' },
  ]
  assert.deepEqual(markPaths(marks, same).map(({ key, count }) => [key, count]), [['accent', 1], ['warn-dashed', 2], ['warn', 1]])
})

test('places each box on the screen around its object, with a gap', () => {
  // The screen's y runs down, so the top of the box comes from its largest y.
  const place = ({ x, y }: { x: number; y: number }) => ({ x: x * 10, y: 100 - y * 10 })
  const [path] = markPaths([{ key: 'a', box: [1, 2, 3, 5], tone: 'accent' }], place)
  assert.equal(path.d, 'M7 47h26v36h-26Z')
})

test('a point still gets a box that can be seen', () => {
  const [path] = markPaths([{ key: 'a', box: [4, 4, 4, 4], tone: 'accent' }], same)
  assert.equal(path.d, 'M1 1h7v7h-7Z')
})

test('nothing to point out draws nothing', () => {
  assert.deepEqual(markPaths([], same), [])
})
