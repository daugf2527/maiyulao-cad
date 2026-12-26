import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Shape } from '../../../../shared/types.ts'
import { commandOn, type Input } from '../changes/testing.ts'
import { ringOf } from '../../../lib/shapes.ts'
import type { ScriptTool } from '../../../lib/types.ts'

const { command } = commandOn({
  A: ['LINE', false, [{ a: [0, 0], b: [40, 0] }]],
  B: ['LINE', false, [{ a: [0, 0], b: [0, 30] }]],
  P: ['LINE', false, [{ a: [0, 60], b: [40, 60] }]],
  C: ['CIRCLE', true, [{ center: [100, 0], radius: 10, start: 0, sweep: 2 * Math.PI }]],
  BOX: ['LWPOLYLINE', true, ringOf([[200, 0], [300, 0], [300, 100], [200, 100]], [], true)],
  HOLE: ['CIRCLE', true, [{ center: [250, 50], radius: 10, start: 0, sweep: 2 * Math.PI }]],
})
function draws(tool: ScriptTool, inputs: Input[]): Shape[] {
  const { ending } = command(tool, inputs)
  assert.ok(ending && 'draw' in ending, JSON.stringify(ending))
  return ending.draw
}
const only = (tool: ScriptTool, inputs: Input[]): Shape => {
  const shapes = draws(tool, inputs)
  assert.equal(shapes.length, 1)
  return shapes[0]!
}
const refusal = (tool: ScriptTool, inputs: Input[]) => {
  const { ending } = command(tool, inputs)
  return ending && 'problem' in ending ? ending.problem : null
}
/** The parts of a shape that a test is about. */
const some = (shape: Shape, ...keys: string[]) => Object.fromEntries(Object.entries(shape).filter(([key]) => keys.includes(key)))

test('ELLIPSE by an axis or from its center, and the longer half always comes first', () => {
  assert.deepEqual(only('ellipse', [[0, 0], [20, 0], 5]), { type: 'ellipse', center: [10, 0], major_axis: [10, 0], ratio: 0.5 })
  assert.deepEqual(only('ellipse', ['C', [0, 0], [10, 0], [3, 4]]), { type: 'ellipse', center: [0, 0], major_axis: [10, 0], ratio: 0.5 })
  assert.deepEqual(some(only('ellipse', ['C', [0, 0], [10, 0], 20]), 'major_axis', 'ratio'), { major_axis: [-0, 20], ratio: 0.5 })
})

test('DIM is linear after two points, and the pointer or a letter chooses the direction', () => {
  assert.deepEqual(some(only('dimension', [[0, 0], [40, 30], [20, 50]]), 'mode', 'axis', 'style'), { mode: 'linear', axis: 'x', style: 'Plan' })
  assert.deepEqual(some(only('dimension', [[0, 0], [40, 30], [60, 10]]), 'axis'), { axis: 'y' })
  assert.deepEqual(some(only('dimLinear', [[0, 0], [40, 30], 'V', [20, 50]]), 'axis'), { axis: 'y' })
  assert.equal(only('dimension', ['G', [0, 0], [40, 30], [0, 40]]).type, 'dimension')
  // Nothing is left between two points that are straight above each other.
  assert.equal(refusal('dimLinear', [[0, 0], [0, 30], 'H', [5, 50]]), 'EDIT_NO_SIZE')
})

test('DIM of a circle and of an angle', () => {
  assert.deepEqual(some(only('dimRadius', [{ on: [110, 0] }, [120, 0]]), 'mode', 'from', 'to', 'offset'), { mode: 'radius', from: [100, 0], to: [110, 0], offset: 10 })
  assert.deepEqual(some(only('dimension', ['D', { on: [110, 0] }, [103, 0]]), 'mode', 'offset'), { mode: 'diameter', offset: 0 })
  assert.equal(refusal('dimRadius', [{ on: [20, 0] }]), 'EDIT_NOT_ROUND')
  assert.deepEqual(some(only('dimAngular', [{ on: [20, 0] }, { on: [0, 20] }, [10, 10]]), 'mode', 'vertex', 'from', 'to'), { mode: 'angular', vertex: [0, 0], from: [40, 0], to: [0, 30] })
  assert.equal(refusal('dimAngular', [{ on: [20, 0] }, { on: [20, 60] }]), 'EDIT_NO_CORNER')
  assert.equal(refusal('dimAngular', [{ on: [110, 0] }]), 'EDIT_NOT_STRAIGHT')
})

test('LEADER ends with its text on the side that it runs to', () => {
  const [line, first, second, ...rest] = draws('leader', [[0, 0], [10, 10], '', { text: 'Steel' }, { text: 'S275' }, { text: '' }])
  assert.deepEqual(line, { type: 'leader', points: [[0, 0], [10, 10]], style: 'Plan' })
  assert.ok(first?.type === 'text' && second?.type === 'text' && rest.length === 0)
  assert.deepEqual([first.value, first.justify, first.at], ['Steel', 'ML', [12, 10]])
  assert.ok(second.at[1] < first.at[1] && second.at[0] === first.at[0])
  const [, left] = draws('leader', [[0, 0], [-10, 10], 'T', { text: 'Left' }, { text: '' }])
  assert.deepEqual(left?.type === 'text' && [left.justify, left.at], ['MR', [-12, 10]])
  assert.equal(draws('leader', [[0, 0], [10, 10], [20, 10], 'N']).length, 1)
  // One point is no line yet, so there is nothing for a text to stand at.
  assert.equal(command('leader', [[0, 0]]).question?.offer, undefined)
})

test('HATCH fills the area around the point, leaves holes out and keeps its scale', () => {
  const fill = only('hatch', [[210, 50]])
  assert.ok(fill.type === 'hatch')
  assert.deepEqual([fill.pattern, fill.points.length, fill.holes.length, fill.pattern_angle], ['ANSI31', 4, 1, 0])
  assert.ok(fill.pattern_scale! > 0)
  const { settings, ending, kept } = command('hatch', [[210, 50]])
  assert.deepEqual([settings.hatch.scale, ending?.again, kept], [fill.pattern_scale, true, 0])
  assert.equal(refusal('hatch', [[500, 500]]), 'EDIT_NO_AREA')
})

test('HATCH takes another pattern, scale and angle, and a solid fill has neither', () => {
  assert.deepEqual(some(only('hatch', ['P', 'AR-CONC', 'S', 2, 'A', 45, [210, 50]]), 'pattern', 'pattern_scale', 'pattern_angle'), { pattern: 'AR-CONC', pattern_scale: 2, pattern_angle: 45 })
  assert.deepEqual(some(only('hatch', ['P', 'SOLID', [210, 50]]), 'pattern', 'pattern_scale', 'pattern_angle'), { pattern: 'SOLID' })
  assert.deepEqual(command('hatch', ['P', 'SOLID']).question?.options, ['pattern'])
})

test('MTEXT is one object with all its lines, as wide as its box', () => {
  const text = { type: 'mtext', at: [0, 50], value: 'one\n二\n\n{b} \\', width: 100 }
  // The corners may come in any order.
  assert.deepEqual(some(only('mtext', [[0, 50], [100, 0], { text: text.value }]), 'type', 'at', 'value', 'width'), text)
  assert.deepEqual(some(only('mtext', [[100, 0], [0, 50], { text: text.value }]), 'type', 'at', 'value', 'width'), text)
  assert.deepEqual(some(only('mtext', [[0, 0], 'H', 7, [100, 50], { text: 'x' }]), 'height', 'width'), { height: 7, width: 100 })
  assert.equal(command('mtext', [[0, 0], 'H', 7, [100, 50], { text: 'x' }]).settings.textHeight, 7)
  assert.equal(command('mtext', [[0, 0], [100, 50], { text: ' \n ' }]).ending, null)
  assert.equal(command('mtext', [[0, 0], 'H', 7, [100, 50], { text: '' }]).settings.textHeight, 7)
  // Only the corner is one of a box. A height is a distance.
  assert.deepEqual([[[0, 0]], [[0, 0], 'H'], [[0, 0], 'H', [5, 5]]].map((answers) => command('mtext', answers as Parameters<typeof command>[1]).question?.box), [true, undefined, undefined])
})
