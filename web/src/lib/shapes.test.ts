import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Edge, Vec } from '../../shared/types.ts'
import { bulgeArc, edgesOf, ringOf, snapOf } from './shapes.ts'

const near = (actual: number[], wanted: number[]) =>
  actual.forEach((value, i) => assert.ok(Math.abs(value - wanted[i]!) < 1e-9, `${actual} is not ${wanted}`))

test('a bend that nobody can see is a straight line, so its box stays a box', () => {
  const [first, second] = ringOf([[0, 0], [10, 0], [10, 5]], [1e-320, 1e-9, 0], false)
  assert.deepEqual([first, second], [{ a: [0, 0], b: [10, 0] }, { a: [10, 0], b: [10, 5] }])
  assert.ok('center' in ringOf([[0, 0], [10, 0]], [-0.001, 0], false)[0]!)
})

test('where a flat bend becomes straight, the line is the closer one at every size', () => {
  /** How far the middle of what is drawn is from the true middle, at worst. */
  const off = (length: number, bulge: number, draw: (a: Vec, b: Vec) => Edge) => Math.max(...Array.from({ length: 200 }, (_, i) => {
    const turn = i * 0.0314
    const a: Vec = [length * 0.37 * Math.cos(i), length * 0.21 * Math.sin(3 * i)]
    const b: Vec = [a[0] + length * Math.cos(turn), a[1] + length * Math.sin(turn)]
    const edge = draw(a, b)
    const mid = 'sweep' in edge
      ? [edge.center[0] + edge.radius * Math.cos(edge.start + edge.sweep / 2), edge.center[1] + edge.radius * Math.sin(edge.start + edge.sweep / 2)]
      : [(a[0] + b[0]) / 2, (a[1] + b[1]) / 2]
    return Math.hypot(mid[0]! - (a[0] + b[0]) / 2 - (b[1] - a[1]) * bulge / 2, mid[1]! - (a[1] + b[1]) / 2 + (b[0] - a[0]) * bulge / 2)
  }))
  const line = (a: Vec, b: Vec): Edge => ({ a, b })
  for (const length of [1, 1e4, 1e9]) {
    assert.ok(off(length, 1e-9, line) * 10 < off(length, 1e-9, (a, b) => bulgeArc(a, b, 1e-9)), `a line at ${length}`)
    assert.ok(off(length, 1e-7, (a, b) => bulgeArc(a, b, 1e-7)) * 10 < off(length, 1e-7, line), `an arc at ${length}`)
  }
})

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
