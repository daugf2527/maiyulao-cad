import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { DimStyle, Vec } from '../../../shared/types.ts'
import { readStep, type Known } from './steps.ts'

const style = { name: 'Plan', height: 250 } as DimStyle
const known: Known = { layers: [{ name: '0', color: 7 }, { name: 'Wall', color: 1 }, { name: 'Off', color: 1, hidden: true }] as Known['layers'], dimStyles: [style], dimStyle: 'Plan', textHeight: 250, unit: 'mm' }
const read = (step: unknown) => readStep(step, known)
const shape = (step: object) => {
  const found = read({ layer: 'Wall', ...step })
  return typeof found === 'string' ? assert.fail(found) : found.shape
}

test('the AI may leave out what has a usual value', () => {
  assert.deepEqual(read({ type: 'line', from: [0, 0], to: [5, 0] }), { layer: '0', shape: { type: 'line', from: [0, 0], to: [5, 0] } })
  assert.deepEqual(shape({ type: 'polyline', points: [[0, 0], [5, 0], [5, 5]] }), { type: 'polyline', points: [[0, 0], [5, 0], [5, 5]], bulges: [0, 0, 0], closed: false })
  assert.equal((shape({ type: 'text', at: [0, 0], value: 'Hall', height: 250 }) as { rotation_deg: number }).rotation_deg, 0)
  const fill = shape({ type: 'hatch', points: [[0, 0], [9, 0], [9, 9]], holes: [[[1, 1], [2, 1], [2, 2]]], pattern: 'SOLID' })
  assert.deepEqual(fill.type === 'hatch' && [fill.bulges, fill.hole_bulges], [[0, 0, 0], [[0, 0, 0]]])
})

test('a dimension gets its line and its number where the page would put them', () => {
  const size = shape({ type: 'dimension', from: [0, 0], to: [4000, 0], line_at: [1000, -600], axis: 'x' })
  assert.ok(size.type === 'dimension' && size.mode === 'linear' && size.style === 'Plan' && size.dim_line_point[1] === -600)
  assert.match(String(read({ type: 'dimension', from: [0, 0], to: [0, 9], line_at: [5, 5], axis: 'x' })), /needs from, to and line_at/)
  assert.match(String(read({ type: 'dimension', from: [0, 0], to: [9, 0], line_at: [5, 5], style: 'Nope' })), /no dimension style "Nope"/)
})

test('a style and a layer are found in any case, as the CLI finds them, and keep the name of the drawing', () => {
  const size = shape({ type: 'dimension', from: [0, 0], to: [4000, 0], line_at: [1000, -600], axis: 'x', style: 'PLAN' })
  assert.ok(size.type === 'dimension' && size.style === 'Plan')
  // The drawing says STANDARD, and its table has Standard.
  const standard = { name: 'Standard', height: 250 } as DimStyle
  const upper = readStep({ type: 'dimension', from: [0, 0], to: [4000, 0], line_at: [1000, -600], axis: 'x' }, { ...known, dimStyles: [standard], dimStyle: 'STANDARD' })
  assert.ok(typeof upper !== 'string' && upper.shape.type === 'dimension' && upper.shape.style === 'Standard', String(upper))
  assert.equal((read({ type: 'line', layer: 'wall', from: [0, 0], to: [5, 0] }) as { layer: string }).layer, 'Wall')
  assert.match(String(read({ type: 'line', layer: 'OFF', from: [0, 0], to: [5, 0] })), /is hidden/)
  assert.match(String(read({ type: 'line', layer: 'Walls', from: [0, 0], to: [5, 0] })), /no layer "Walls"/)
})

test('a dimension without a style the drawing has hears of the style, not of its points', () => {
  const step = { type: 'dimension', from: [0, 0], to: [4000, 0], line_at: [1000, -600], axis: 'x' }
  for (const dimStyle of ['Gone', '']) {
    const words = String(readStep(step, { ...known, dimStyle }))
    assert.match(words, /is not among its styles\. Give a style that "look" lists/, dimStyle)
    assert.doesNotMatch(words, /needs from, to/)
  }
  assert.match(String(readStep(step, { ...known, dimStyles: [] })), /is not among its styles/)
  assert.match(String(read({ ...step, style: 'Plan 2' })), /no dimension style "Plan 2"/)
  assert.match(String(read({ ...step, style: 7 })), /no dimension style 7/)
  // A style that is there and points that are wrong still say what the points need.
  assert.match(String(read({ ...step, style: 'plan', to: [0, 9] })), /needs from, to and line_at/)
})

test('a line that comes back to its first point is a closed one, as the CLI wants it', () => {
  const back = shape({ type: 'polyline', points: [[0, 0], [5, 0], [5, 5], [0, 0]], bulges: [1, 0, 0, 0] })
  assert.deepEqual(back, { type: 'polyline', points: [[0, 0], [5, 0], [5, 5]], bulges: [1, 0, 0], closed: true })
  const fill = shape({ type: 'hatch', points: [[0, 0], [9, 0], [9, 9], [0, 0]], pattern: 'SOLID' })
  assert.equal(fill.type === 'hatch' && fill.points.length, 3)
})

test('a small area far from 0 is still an area, and one without any is none', () => {
  const at = (points: Vec[], [x, y]: Vec): Vec[] => points.map(([a, b]) => [a + x, b + y])
  for (const far of [[0, 0], [1e8, 1e8], [-1e8, 3e8], [1e12, 1e12]] as Vec[]) {
    for (const size of [1, 0.125]) {
      const fill = { layer: 'Wall', type: 'hatch', pattern: 'SOLID', points: at([[0, 0], [size, 0], [size, size]], far) }
      assert.notEqual(typeof read(fill), 'string', `${far} ${size}`)
    }
    assert.match(String(read({ layer: 'Wall', type: 'hatch', pattern: 'SOLID', points: at([[0, 0], [1, 1], [3, 3]], far) })), /around an area/, String(far))
  }
})

test('a hole that comes back to its first point is read like the outline, and keeps its bends', () => {
  const bent = shape({ type: 'hatch', points: [[0, 0], [9, 0], [9, 9]], holes: [[[1, 1], [3, 1], [3, 3], [1, 1]]], hole_bulges: [[1, 0, 0, 0]], pattern: 'SOLID' })
  assert.deepEqual(bent.type === 'hatch' && [bent.holes, bent.hole_bulges], [[[[1, 1], [3, 1], [3, 3]]], [[1, 0, 0]]])
  const plain = shape({ type: 'hatch', points: [[0, 0], [9, 0], [9, 9], [0, 0]], holes: [[[1, 1], [3, 1], [3, 3], [1, 1]], [[5, 1], [6, 1], [6, 2]]], pattern: 'ANSI31' })
  assert.deepEqual(plain.type === 'hatch' && [plain.holes, plain.hole_bulges], [[[[1, 1], [3, 1], [3, 3]], [[5, 1], [6, 1], [6, 2]]], [[0, 0, 0], [0, 0, 0]]])
  // A hole of two points is an area only with a bend, as for the outline.
  const lens = shape({ type: 'hatch', points: [[0, 0], [9, 0], [9, 9]], holes: [[[1, 1], [3, 1]]], hole_bulges: [[1, 1]], pattern: 'SOLID' })
  assert.deepEqual(lens.type === 'hatch' && lens.holes, [[[1, 1], [3, 1]]])
})

test('a hole that is not around anything is refused in words, before the CLI runs', () => {
  const outline = { type: 'hatch', points: [[0, 0], [9, 0], [9, 9]], pattern: 'SOLID' }
  const holes: Vec[][] = [[[1, 1], [3, 1], [1, 1]], [[1, 1], [3, 1], [3, 1], [3, 3]], [[1, 1], [2, 1], [3, 1]], [[1, 1], [3, 1]], [[1, 1], [3, 1], [3, 3], [1, 1], [1, 1]]]
  for (const hole of holes) assert.match(String(read({ ...outline, holes: [[[5, 1], [6, 1], [6, 2]], hole] })), /^A hatch needs .*Each hole is an area/, JSON.stringify(hole))
  // Bends that fit neither the hole nor its points without the last are still refused.
  assert.match(String(read({ ...outline, holes: [[[1, 1], [3, 1], [3, 3], [1, 1]]], hole_bulges: [[0, 0]] })), /^A hatch needs/)
  assert.match(String(read({ ...outline, holes: [[[1, 1], [3, 1], [3, 3]]], hole_bulges: [[0, 0, 0], [0, 0, 0]] })), /^A hatch needs/)
})

test('an ellipse and a long text can be drawn, and the bends of holes stay', () => {
  assert.deepEqual(shape({ type: 'ellipse', center: [0, 0], major_axis: [5, 0], ratio: 0.5 }), { type: 'ellipse', center: [0, 0], major_axis: [5, 0], ratio: 0.5 })
  assert.deepEqual(shape({ type: 'mtext', at: [0, 0], value: 'a\nb', height: 2 }), { type: 'mtext', at: [0, 0], value: 'a\nb', height: 2, width: 0 })
  const fill = shape({ type: 'hatch', points: [[0, 0], [9, 0], [9, 9]], holes: [[[1, 1], [3, 1], [3, 3]]], hole_bulges: [[1, 0, 0]], pattern: 'SOLID' })
  assert.deepEqual(fill.type === 'hatch' && fill.hole_bulges, [[1, 0, 0]])
  assert.match(String(read({ type: 'ellipse', center: [0, 0], major_axis: [0, 0], ratio: 0.5 })), /^A ellipse needs/)
  assert.match(String(read({ type: 'mtext', at: [0, 0], value: ' ', height: 2 })), /^A mtext needs/)
})

test('what cannot be drawn is said in words that the AI can use', () => {
  const why = (step: unknown) => {
    const found = read(step)
    return typeof found === 'string' ? found : assert.fail(JSON.stringify(found))
  }
  for (const step of [null, 7, [], {}, { type: 'script' }, { type: 'insert' }, { type: 'constructor' }]) assert.match(why(step), /^Each step needs a type/)
  assert.match(why({ type: 'line', layer: 'walls', from: [0, 0], to: [1, 1] }), /There is no layer "walls"/)
  assert.match(why({ type: 'line', layer: 'Off', from: [0, 0], to: [1, 1] }), /hidden/)
  const bad: object[] = [
    { type: 'line', from: [0, 0], to: [0, 0] }, { type: 'line', from: [0, 0] }, { type: 'line', from: ['0', 0], to: [1, 1] }, { type: 'line', from: [0, null], to: [1, 1] },
    { type: 'polyline', points: [[0, 0]] }, { type: 'polyline', points: [[1, 1], [1, 1]] }, { type: 'polyline', points: 'x' }, { type: 'polyline', points: [[0, 0], [1, 1]], bulges: [0] },
    { type: 'circle', center: [0, 0], radius: 0 }, { type: 'circle', center: [0, 0], radius: -4 }, { type: 'arc', center: [0, 0], radius: 5, start_deg: 0 },
    { type: 'text', at: [0, 0], value: '', height: 5 }, { type: 'text', at: [0, 0], value: 'a\nb', height: 5 }, { type: 'text', at: [0, 0], value: 'x'.repeat(256), height: 5 }, { type: 'text', at: [0, 0], value: 'a', height: 0 },
    { type: 'hatch', points: [[0, 0], [1, 1]], pattern: 'SOLID' }, { type: 'hatch', points: [[0, 0], [1, 1], [1, 0]], pattern: 'NOPE' }, { type: 'hatch', points: [[0, 0], [1, 1], [1, 0]], holes: 'x', pattern: 'SOLID' },
  ]
  // Each of these costs a run of the CLI, which refuses them too.
  bad.push(
    { type: 'arc', center: [0, 0], radius: 5, start_deg: 0, end_deg: 360 }, { type: 'arc', center: [0, 0], radius: 5, start_deg: 90, end_deg: 90 },
    { type: 'polyline', points: [[0, 0], [5, 0], [5, 0], [9, 9]] }, { type: 'polyline', points: [[0, 0], [0, 0]] }, { type: 'hatch', points: [[0, 0], [5, 0], [9, 0]], pattern: 'SOLID' },
    { type: 'text', at: [0, 0], value: '   ', height: 5 }, { type: 'text', at: [0, 0], value: 'half \ud83d', height: 5 },
  )
  assert.match(why({ type: 'line', from: [0, 0], to: [1e300, 1] }), /further out/)
  assert.match(why({ type: 'hatch', points: [[0, 0], [1, 1], [1e20, 0]], pattern: 'SOLID' }), /further out/)
  for (const step of bad) assert.match(why(step), /^A \w+ needs /, JSON.stringify(step))
})
