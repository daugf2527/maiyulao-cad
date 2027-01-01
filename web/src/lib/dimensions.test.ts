import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { DimStyle, Dimension, Edge, Point } from '../../shared/types.ts'
import { angleSize, axisFor, dimensionEdges, dimensionText, roundSize, straightSize } from './dimensions.ts'
import { lengthOf } from './edges.ts'

const STYLE: DimStyle = { name: 'Plan', height: 2, decimals: 1, comma: false }
const at = (x: number, y: number): Point => ({ x, y })
const near = (actual: number[], wanted: number[]) =>
  assert.ok(actual.length === wanted.length && actual.every((value, i) => Math.abs(value - wanted[i]!) < 1e-9), `${actual} is not ${wanted}`)
const says = (size: Dimension | null) => dimensionText(size!, STYLE)

test('the pointer chooses across or up by the side that it is on', () => {
  assert.equal(axisFor(at(0, 0), at(40, 30), at(20, 60)), 'x')
  assert.equal(axisFor(at(0, 0), at(40, 30), at(-20, 10)), 'y')
})

test('text that stays level is clear of its line, and of the object when there is no room before it', () => {
  const level: DimStyle = { ...STYLE, isLevel: true }
  const size = (a: Point, b: Point, line: Point, axis: 'x' | 'y') => straightSize(a, b, line, axis, level)!
  // "30" is 3.2 wide and 2 high, so its middle is 2.6 beside a line that goes up.
  near(size(at(0, 0), at(0, 30), at(-20, 5), 'y').text_middle_point, [-22.6, 15])
  near(size(at(0, 0), at(0, 30), at(20, 5), 'y').text_middle_point, [17.4, 15])
  near(size(at(0, 0), at(0, 30), at(4, 5), 'y').text_middle_point, [6.6, 15])
  near(size(at(0, 0), at(40, 0), at(5, 50), 'x').text_middle_point, [20, 52])
  assert.equal(dimensionText(size(at(0, 0), at(0, 30), at(4, 5), 'y'), level).turn, 0)
})

test('a straight size reads from below or from the right, with its text above the line', () => {
  const across = straightSize(at(0, 0), at(40, 30), at(5, 50), 'x', STYLE)!
  near(across.text_middle_point, [20, 52])
  assert.deepEqual(says(across), { value: '40', turn: 0 })
  assert.deepEqual(dimensionEdges(across), [{ a: [0, 0], b: [0, 50] }, { a: [0, 50], b: [40, 50] }, { a: [40, 50], b: [40, 30] }])

  const up = straightSize(at(0, 0), at(40, 30), at(-20, 5), 'y', STYLE)!
  near(up.text_middle_point, [-22, 15])
  assert.deepEqual(says(up), { value: '30', turn: 90 })

  const aligned = straightSize(at(40, 30), at(0, 0), at(0, 10), null, STYLE)!
  const { value, turn } = says(aligned)
  assert.equal(value, '50')
  near([turn], [(Math.atan2(30, 40) * 180) / Math.PI])
  assert.equal(dimensionText(straightSize(at(0, 0), at(2.5, 0), at(0, 9), 'x', STYLE)!, { ...STYLE, comma: true }).value, '2,5')
})

test('there is no size without a distance or without room for its line', () => {
  assert.equal(straightSize(at(0, 0), at(0, 0), at(5, 5), null, STYLE), null)
  assert.equal(straightSize(at(0, 0), at(0, 30), at(5, 5), 'x', STYLE), null)
  assert.equal(straightSize(at(0, 0), at(40, 0), at(20, 0), 'x', STYLE), null)
})

test('a radius and a diameter end at the pointer, or on the circle when it is inside', () => {
  const circle = { center: [10, 10] as [number, number], radius: 5 }
  const radius = roundSize('radius', circle, at(30, 10), STYLE)!
  assert.deepEqual(dimensionEdges(radius), [{ a: [10, 10], b: [30, 10] }])
  assert.equal(says(radius).value, 'R5')
  const diameter = roundSize('diameter', circle, at(12, 10), STYLE)!
  assert.deepEqual(dimensionEdges(diameter), [{ a: [5, 10], b: [15, 10] }])
  assert.equal(says(diameter).value, 'Ø10')
  assert.equal(roundSize('radius', circle, at(10, 10), STYLE), null)
})

test('an angle is the one that the pointer is in', () => {
  const [level, steep]: Edge[] = [{ a: [-40, 0], b: [40, 0] }, { a: [-20, -20], b: [20, 20] }]
  for (const [x, y, degrees] of [[20, 5, 45], [0, 20, 135], [-20, -5, 45], [0, -20, 135]] as const) {
    const size: Dimension = angleSize(level!, steep!, at(x, y), STYLE)!
    assert.equal(says(size).value, `${degrees}°`)
    near([lengthOf(dimensionEdges(size)[0]!)], [(Math.hypot(x, y) * degrees * Math.PI) / 180])
  }
  assert.equal(angleSize(level!, { a: [0, 5], b: [10, 5] }, at(1, 1), STYLE), null)
})
