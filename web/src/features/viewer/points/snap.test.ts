import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Point, SnapGeometry } from '../../../../shared/types.ts'
import { indexEdges } from '../../../lib/edgeIndex.ts'
import { findSnap } from './snap.ts'

const geometry: SnapGeometry = {
  layers: ['Walls', 'Doors'],
  objects: ['1', '2', '3', '4', '5', '6'].map((handle_hex) => ({ handle_hex, etype: 'LINE', closed: false })),
  edges: [
    { a: [0, 0], b: [100, 0], layer: 0, owner: 0 },
    { a: [30, -20], b: [30, 20], layer: 0, owner: 1 },
    { a: [0, 50], b: [100, 50], layer: 1, owner: 2 },
    { center: [200, 0], radius: 10, start: 0, sweep: 2 * Math.PI, layer: 0, owner: 3 },
    { center: [70, 0], radius: 5, start: 0, sweep: -Math.PI / 2, layer: 0, owner: 4 },
  ],
  ends: [{ at: [300, 300], layer: 0, owner: 5 }],
}
const index = indexEdges(geometry)
const nothing = new Set<string>()
const look = (x: number, y: number, more: { from?: Point; hidden?: Set<string>; gone?: Set<string> } = {}) =>
  findSnap({
    indexes: [index], at: { x, y }, reach: 2, leftOut: { hidden: more.hidden ?? nothing, gone: more.gone ?? nothing }, from: more.from,
  })
const expect = (snap: ReturnType<typeof look>, kind: string, x: number, y: number) => {
  assert.equal(snap?.kind, kind)
  assert.ok(Math.hypot(snap!.at.x - x, snap!.at.y - y) < 1e-9, JSON.stringify(snap))
}

test('finds the exact ends and middle of a line', () => {
  expect(look(1, 1), 'endpoint', 0, 0)
  expect(look(50.5, 1), 'midpoint', 50, 0)
  expect(look(300.4, 299.5), 'endpoint', 300, 300)
})

test('finds where lines and arcs really cross', () => {
  expect(look(30.8, 0.6), 'intersection', 30, 0)
  const circle = { center: [50, 40] as [number, number], radius: 20, start: 0, sweep: 2 * Math.PI, layer: 0, owner: 3 }
  const arcs = indexEdges({ ...geometry, edges: [...geometry.edges, circle] })
  const x = 50 + Math.sqrt(20 ** 2 - 10 ** 2)
  expect(findSnap({ indexes: [arcs], at: { x: x + 0.3, y: 50.2 }, reach: 1, leftOut: { hidden: nothing, gone: nothing } }), 'intersection', x, 50)
})

test('circles give quadrants, and their centre from anywhere on the edge', () => {
  expect(look(210.5, 0.5), 'quadrant', 210, 0)
  expect(look(200.5, 0.5), 'center', 200, 0)
  expect(look(200 + 10 * Math.cos(0.7), 10 * Math.sin(0.7)), 'center', 200, 0)
})

test('a clockwise arc has its own ends and nothing on its missing side', () => {
  expect(look(70.4, -5.4), 'endpoint', 70, -5)
  assert.equal(look(66.5, 4), null)
})

test('perpendicular needs a first point', () => {
  assert.equal(look(80.5, 50.5), null)
  expect(look(80.5, 50.5, { from: { x: 80, y: 7 } }), 'perpendicular', 80, 50)
})

test('hidden layers, changed objects and empty space give nothing', () => {
  assert.equal(look(1, 1, { gone: new Set(['1']) }), null)
  assert.equal(look(1, 50, { hidden: new Set(['Doors']) }), null)
  assert.equal(look(150, 150), null)
})
