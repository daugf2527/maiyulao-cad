import assert from 'node:assert/strict'
import { test } from 'node:test'
import { bulgeArc, edgesOf, snapOf } from './shapes.ts'

const near = (actual: number[], wanted: number[]) =>
  actual.forEach((value, i) => assert.ok(Math.abs(value - wanted[i]!) < 1e-9, `${actual} is not ${wanted}`))

test('a bulge of 1 is half a circle, and a negative one bends the other way', () => {
  const left = bulgeArc([0, 0], [10, 0], 1)
  near([...left.center, left.radius, left.sweep], [5, 0, 5, Math.PI])
  const quarter = bulgeArc([10, 0], [0, 10], Math.tan(Math.PI / 8))
  near([...quarter.center, quarter.radius, quarter.start], [0, 0, 10, 0])
  near([...bulgeArc([0, 10], [10, 0], -Math.tan(Math.PI / 8)).center], [0, 0])
})

test('new shapes can be snapped to at once', () => {
  const box = { type: 'polyline', points: [[0, 0], [10, 0], [10, 5]], bulges: [0, 1, 0], closed: true } as const
  const snap = snapOf([{ layer: 'Walls', shapes: [{ ...box, points: [...box.points] as [number, number][], bulges: [...box.bulges] }] }])
  assert.deepEqual([snap.layers, snap.edges.map((edge) => 'sweep' in edge)], [['Walls'], [false, true, false]])
  const [arc] = edgesOf({ type: 'arc', center: [0, 0], radius: 1, start_deg: 350, end_deg: 20 })
  assert.ok(arc && 'sweep' in arc)
  near([arc.sweep], [Math.PI / 6])
})
