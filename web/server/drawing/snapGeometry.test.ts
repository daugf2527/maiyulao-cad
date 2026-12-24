import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Arc, Edge, Vec } from '../../shared/types.ts'
import { snapGeometry } from './snapGeometry.ts'

const close = (a: number, b: number) => assert.ok(Math.abs(a - b) < 1e-6, `${a} is not ${b}`)
const steps = (center: Vec, radius: number, from: number, sweep: number, count: number): Vec[] =>
  Array.from({ length: count + 1 }, (_, i) => {
    const angle = from + (sweep * i) / count
    return [center[0] + radius * Math.cos(angle), center[1] + radius * Math.sin(angle)]
  })
const entity = (etype: string, points: Vec[], closed = false) => ({ handle_hex: '1F', etype, layer: 'Walls', points, closed })
const isArc = <T extends Edge>(edge: T): edge is T & Arc => 'sweep' in edge
function read(...pieces: Parameters<typeof snapGeometry>[0]) {
  const { edges, ...rest } = snapGeometry(pieces)
  return { ...rest, edges, arcs: edges.filter(isArc), lines: edges.filter((edge) => !isArc(edge)) }
}

test('a rounded corner in a polyline becomes one arc between two lines', () => {
  const corner = steps([70010, 48010], 10, -Math.PI / 2, Math.PI / 2, 16)
  const { edges, lines, arcs } = read(entity('LWPOLYLINE', [[70000, 48000], ...corner, [70020, 48050]]))
  assert.equal(lines.length, 2)
  assert.equal(arcs.length, 1)
  close(arcs[0]!.center[0], 70010)
  close(arcs[0]!.center[1], 48010)
  close(arcs[0]!.radius, 10)
  close(arcs[0]!.sweep, Math.PI / 2)
  assert.deepEqual(edges.map(isArc), [false, true, false])
})

test('every edge knows its object, and a block owns the lines inside it', () => {
  const inside = { ...entity('LINE', [[0, 0], [1, 0]]), handle_hex: '2A', insert_handle_path: ['B0', 'C0'] }
  const { objects, edges } = read(entity('LINE', [[0, 0], [5, 0]]), inside, { ...inside, handle_hex: '2B' })
  assert.deepEqual(objects, [{ handle_hex: '1F', etype: 'LINE', closed: false }, { handle_hex: 'B0', etype: 'INSERT', closed: false }])
  assert.deepEqual(edges.map((edge) => edge.owner), [0, 1, 1])
})

test('shapes with real corners keep every corner', () => {
  const hexagon = steps([0, 0], 5, 0, 2 * Math.PI, 6).slice(0, 6)
  const { lines, arcs } = read(entity('LWPOLYLINE', hexagon, true))
  assert.equal(lines.length, 6)
  assert.equal(arcs.length, 0)
})

test('circles, clockwise arcs and curves', () => {
  const { arcs, ends } = read(
    entity('CIRCLE', steps([3, 4], 2, 0, 2 * Math.PI, 64).slice(0, 64), true),
    entity('ARC', steps([0, 0], 5, Math.PI, -Math.PI / 2, 16)),
    entity('SPLINE', [[0, 0], [1, 2], [3, 1]]),
  )
  close(arcs[0]!.center[0], 3)
  close(arcs[0]!.sweep, 2 * Math.PI)
  close(arcs[1]!.sweep, -Math.PI / 2)
  assert.deepEqual(ends.map((e) => e.at), [[0, 0], [3, 1]])
})

test('a circle seen from its side is not mistaken for a round one', () => {
  const flat = steps([0, 0], 5, 0, 2 * Math.PI, 64).slice(0, 64).map(([, y]): Vec => [7, y])
  assert.deepEqual(read(entity('CIRCLE', flat, true)).arcs, [])
})
