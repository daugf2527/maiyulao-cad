import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Vec } from '../../shared/types.ts'
import { snapGeometry, type CliEntity } from './snapGeometry.ts'

const close = (a: number, b: number) => assert.ok(Math.abs(a - b) < 1e-6, `${a} is not ${b}`)
const steps = (center: Vec, radius: number, from: number, sweep: number, count: number): Vec[] =>
  Array.from({ length: count + 1 }, (_, i) => {
    const angle = from + (sweep * i) / count
    return [center[0] + radius * Math.cos(angle), center[1] + radius * Math.sin(angle)]
  })
const entity = (etype: string, points: Vec[], closed = false): CliEntity => ({ etype, layer: 'Walls', points, closed })

test('a rounded corner in a polyline becomes one arc between two lines', () => {
  const corner = steps([70010, 48010], 10, -Math.PI / 2, Math.PI / 2, 16)
  const { lines, arcs } = snapGeometry([entity('LWPOLYLINE', [[70000, 48000], ...corner, [70020, 48050]])])
  assert.equal(lines.length, 2)
  assert.equal(arcs.length, 1)
  close(arcs[0]!.center[0], 70010)
  close(arcs[0]!.center[1], 48010)
  close(arcs[0]!.radius, 10)
  close(arcs[0]!.sweep, Math.PI / 2)
})

test('shapes with real corners keep every corner', () => {
  const hexagon = steps([0, 0], 5, 0, 2 * Math.PI, 6).slice(0, 6)
  const { lines, arcs } = snapGeometry([entity('LWPOLYLINE', hexagon, true)])
  assert.equal(lines.length, 6)
  assert.equal(arcs.length, 0)
})

test('circles, clockwise arcs and curves', () => {
  const { arcs, ends } = snapGeometry([
    entity('CIRCLE', steps([3, 4], 2, 0, 2 * Math.PI, 64).slice(0, 64), true),
    entity('ARC', steps([0, 0], 5, Math.PI, -Math.PI / 2, 16)),
    entity('SPLINE', [[0, 0], [1, 2], [3, 1]]),
  ])
  close(arcs[0]!.center[0], 3)
  close(arcs[0]!.sweep, 2 * Math.PI)
  close(arcs[1]!.sweep, -Math.PI / 2)
  assert.deepEqual(ends.map((e) => e.at), [[0, 0], [3, 1]])
})

test('a circle seen from its side is not mistaken for a round one', () => {
  const flat = steps([0, 0], 5, 0, 2 * Math.PI, 64).slice(0, 64).map(([, y]): Vec => [7, y])
  assert.deepEqual(snapGeometry([entity('CIRCLE', flat, true)]).arcs, [])
})
