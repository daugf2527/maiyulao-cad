import assert from 'node:assert/strict'
import { test } from 'node:test'
import { gridStep, toGrid } from './gridStep.ts'
import { cross, polarGuide, track } from './track.ts'

const near = (p: { x: number; y: number } | null | undefined, x: number, y: number) =>
  assert.ok(p && Math.hypot(p.x - x, p.y - y) < 1e-9, JSON.stringify(p))
const origin = { x: 0, y: 0 }
const flat = (y: number) => ({ from: { x: 0, y }, angle: 0 })
const upright = (x: number) => ({ from: { x, y: 0 }, angle: Math.PI / 2 })

test('polar holds the pointer on the closest angle, and only near it', () => {
  const guide = polarGuide(origin, { x: 100, y: 97 }, 45)
  near(track([guide], { x: 100, y: 97 }, 5)?.at, 98.5, 98.5)
  assert.equal(track([polarGuide(origin, { x: 100, y: 60 }, 45)], { x: 100, y: 60 }, 5), null)
  assert.equal(track([polarGuide(origin, { x: 1, y: 1 }, 45)], { x: 1, y: 1 }, 5), null)
})

test('two guides hold the pointer where they cross', () => {
  near(cross(flat(50), upright(80)), 80, 50)
  assert.equal(cross(flat(50), flat(60)), null)
  const found = track([flat(50), upright(80)], { x: 82, y: 49 }, 5)
  near(found?.at, 80, 50)
  assert.equal(found?.guides.length, 2)
  near(track([flat(50), upright(80)], { x: 40, y: 49 }, 5)?.at, 40, 50)
})

test('ortho keeps its line, and still stops where another guide crosses it', () => {
  const fixed = flat(0)
  near(track([upright(80)], { x: 78, y: 30 }, 5, fixed)?.at, 80, 0)
  near(track([upright(80)], { x: 40, y: 30 }, 5, fixed)?.at, 40, 0)
})

test('the grid keeps round numbers at every zoom', () => {
  assert.deepEqual([0.01, 0.1, 1, 3, 1000].map(gridStep), [0.2, 2, 20, 50, 20000])
  assert.deepEqual(toGrid({ x: 34, y: -26 }, 10), { x: 30, y: -30 })
})
