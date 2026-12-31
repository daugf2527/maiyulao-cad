import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Edge, SnapGeometry, Vec } from '../../shared/types.ts'
import { indexEdges } from './edgeIndex.ts'
import { regionFinder } from './region.ts'
import { pointsOf, ringOf } from './shapes.ts'

const line = (a: Vec, b: Vec): Edge => ({ a, b })
const circle = (center: Vec, radius: number): Edge => ({ center, radius, start: 0, sweep: 2 * Math.PI })
const box = (x: number, y: number, w: number, h: number) => ringOf([[x, y], [x + w, y], [x + w, y + h], [x, y + h]], [], true)
/** Each argument is one object. */
function finder(...objects: Edge[][]) {
  const geometry: SnapGeometry = {
    layers: ['0'], ends: [],
    objects: objects.map((_, i) => ({ handle_hex: `${i}`, etype: 'LINE', closed: false })),
    edges: objects.flatMap((edges, owner) => edges.map((edge) => ({ ...edge, owner, layer: 0 }))),
  }
  const find = regionFinder(indexEdges(geometry), { hidden: new Set(), gone: new Set() })
  return (x: number, y: number) => {
    const region = find({ x, y })
    if (!region || region === 'busy') return region
    return [region.outer, ...region.holes].map(({ area, edges }) => [Number(area.toFixed(3)), edges.length])
  }
}

test('finds one closed object, and nothing outside it', () => {
  const at = finder(box(0, 0, 10, 5))
  assert.deepEqual(at(3, 3), [[50, 4]])
  assert.equal(at(20, 3), null)
  assert.equal(at(-1, 2), null)
})

test('follows separate lines that cross each other or end on each other', () => {
  // A room whose walls run on past the corners, with a wall that ends on another one.
  const at = finder([line([-5, 0], [25, 0])], [line([-5, 10], [25, 10])], [line([0, -5], [0, 15])], [line([20, -5], [20, 15])], [line([8, 0], [8, 10])])
  assert.deepEqual(at(3, 3), [[80, 4]])
  assert.deepEqual(at(12, 9), [[120, 4]])
  assert.equal(at(-2, 5), null)
})

test('leaves out what is inside, but only the outermost of it', () => {
  const at = finder(box(0, 0, 100, 100), box(20, 20, 30, 30), box(25, 25, 10, 10), [circle([75, 75], 10)], [line([70, 20], [80, 30])])
  assert.deepEqual(at(5, 5), [[10000, 4], [-900, 4], [-314.159, 1]])
  assert.deepEqual(at(22, 22), [[900, 4], [-100, 4]])
  assert.deepEqual(at(75, 75), [[314.159, 1]])
})

test('lines that lead nowhere do not change the area', () => {
  const at = finder(box(0, 0, 10, 10), [line([5, 0], [5, 4])], [line([5, 4], [7, 6])], [line([2, 8], [3, 8])])
  assert.deepEqual(at(1, 1), [[100, 4]])
})

test('an inner shape that hangs on the outline is a hole of its own', () => {
  const tied = finder(box(0, 0, 100, 100), box(40, 40, 20, 20), [line([0, 50], [40, 50])])
  assert.deepEqual(tied(5, 5)!.length, 2)
  assert.equal((tied(5, 5) as number[][])[1]![0], -400)
  // It touches the outline in one corner.
  const touching = finder(box(0, 0, 100, 100), ringOf([[0, 50], [20, 40], [20, 60]], [], true))
  assert.deepEqual((touching(50, 50) as number[][]).map(([area]) => area), [10000, -200])
})

test('goes round arcs and circles, also where a line only touches them', () => {
  const half = finder([line([-10, 0], [10, 0])], [{ center: [0, 0], radius: 10, start: 0, sweep: Math.PI }])
  assert.deepEqual(half(1, 5), [[157.08, 2]])
  const cut = finder([circle([0, 0], 10)], [line([-20, 0], [20, 0])])
  assert.deepEqual([cut(0, 5), cut(0, -5)], [[[157.08, 2]], [[157.08, 2]]])
  // Two straight lines that run into a round end, as on a slot.
  const slot = finder([line([0, 0], [20, 0])], [line([0, 10], [20, 10])], [{ center: [20, 5], radius: 5, start: -Math.PI / 2, sweep: Math.PI }], [{ center: [0, 5], radius: 5, start: Math.PI / 2, sweep: Math.PI }])
  assert.deepEqual(slot(5, 5), [[278.54, 4]])
})

test('the same line twice does not stop it', () => {
  const at = finder(box(0, 0, 10, 10), [line([0, 0], [10, 0])], [line([2, 10], [12, 10])])
  assert.equal((at(5, 5) as number[][])[0]![0], 100)
})

test('works far from zero, with ends that do not quite touch', () => {
  const at = finder([line([5e6, 5e6], [5e6 + 1000, 5e6])], [line([5e6 + 1000, 5e6 + 1e-6], [5e6 + 1000, 5e6 + 500])], [line([5e6 + 1000, 5e6 + 500], [5e6, 5e6 + 500])], [line([5e6, 5e6 + 500], [5e6 - 1e-6, 5e6])])
  assert.equal(Math.round((at(5e6 + 10, 5e6 + 10) as number[][])[0]![0]!), 500000)
})

test('an outline becomes points and bends, and back', () => {
  const { points, bulges } = pointsOf([circle([5, 5], 2)])
  assert.deepEqual([points.length, bulges.map((bulge) => Number(bulge.toFixed(6)))], [2, [1, 1]])
  assert.equal(ringOf(points, bulges, true).length, 2)
})

test('finds the same holes wherever the point is', () => {
  const at = finder(box(0, 0, 100, 100), [circle([50, 50], 20)], [circle([50, 50], 5)])
  for (const [x, y] of [[10, 50], [10, 10], [90, 50], [50, 90], [50, 10]] as const) assert.deepEqual(at(x, y), [[10000, 4], [-1256.637, 1]], `${x},${y}`)
  assert.deepEqual(at(35, 50), [[1256.637, 1], [-78.54, 1]])
})

test('a hole may touch the outline or another hole, on any side', () => {
  const triangle = (...points: [number, number][]) => ringOf(points, [], true)
  for (const hole of [
    triangle([100, 50], [80, 60], [80, 40]), triangle([0, 50], [20, 40], [20, 60]), triangle([50, 100], [40, 80], [60, 80]), triangle([50, 0], [60, 20], [40, 20]),
  ]) assert.deepEqual(finder(box(0, 0, 100, 100), hole)(5, 5), [[10000, 4], [-200, 3]])
  const two = finder(box(0, 0, 100, 100), triangle([50, 50], [30, 60], [30, 40]), triangle([50, 50], [70, 40], [70, 60]))(5, 5) as number[][]
  assert.equal(two.reduce((sum, [area]) => sum + area!, 0), 9600)
})

test('shapes that were drawn twice count once', () => {
  assert.deepEqual(finder(box(0, 0, 100, 100), box(0, 0, 100, 100))(5, 5), [[10000, 4]])
  assert.deepEqual(finder(box(0, 0, 100, 100), [circle([50, 50], 10)], [circle([50, 50], 10)])(5, 5), [[10000, 4], [-314.159, 1]])
  assert.deepEqual(finder(box(0, 0, 10, 10), [line([0, 1], [0, 7])], [line([0, 4], [0, 5])])(5, 5), [[100, 4]])
})

test('a point just inside a circle is inside it', () => {
  const at = finder(box(-500, -500, 1000, 1000), [circle([0, 0], 100)])
  const turn = (182.5 * Math.PI) / 180
  assert.deepEqual(at(99.95 * Math.cos(turn), 99.95 * Math.sin(turn)), [[31415.927, 1]])
  assert.deepEqual(at(100.05 * Math.cos(turn), 100.05 * Math.sin(turn)), [[1000000, 4], [-31415.927, 1]])
})

test('gives up on an area that is too detailed, before the page stands still', () => {
  const circles = Array.from({ length: 10_000 }, (_, i) => [circle([5 + (i % 100) * 10, 5 + Math.floor(i / 100) * 10], 2)])
  const at = finder(box(-1, -1, 1002, 1002), ...circles)
  const start = performance.now()
  assert.equal(at(0, 0), 'busy')
  assert.ok(performance.now() - start < 1500)
})
