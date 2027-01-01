import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Shape } from '../../../../shared/types.ts'
import { lengthOf } from '../../../lib/edges.ts'
import { boxOfShape, boxOfSteps, forward, penAt, stepTime, traceOf, type Progress } from './pen.ts'

const line: Shape = { type: 'line', from: [0, 0], to: [100, 0] }
const door: Shape = { type: 'arc', center: [0, 0], radius: 900, start_deg: 0, end_deg: 90 }
const round = (values: Iterable<number>) => [...values].map(Math.round)

test('the pen goes to where a step begins, draws all of it, and ends where the step ends', () => {
  const trace = traceOf(line)
  const from = { x: -50, y: 40 }
  assert.deepEqual(penAt(trace, from, 0), { tip: from, drawn: [] })
  let before = 0
  for (let share = 0; share <= 1; share += 0.05) {
    const length = penAt(trace, from, share).drawn.reduce((sum, edge) => sum + lengthOf(edge), 0)
    assert.ok(length >= before && length <= 100.001, `${share}: ${length}`)
    before = length
  }
  const { tip, drawn } = penAt(trace, from, 1)
  assert.deepEqual([tip, drawn.length], [{ x: 100, y: 0 }, 1])
})

test('a text has no line to follow, so the pen only goes there', () => {
  const trace = traceOf({ type: 'text', at: [7, 8], height: 2, value: 'BEDROOM', rotation_deg: 0 } as Shape)
  assert.deepEqual(penAt(trace, { x: 0, y: 0 }, 1), { tip: { x: 7, y: 8 }, drawn: [] })
})

test('a long text is found where it hangs, not at the zero point', () => {
  const long = { type: 'mtext', at: [1000, 2000], value: 'ab\ncdef', height: 10, width: 0 } as Shape
  assert.deepEqual(traceOf(long).start, { x: 1000, y: 2000 })
  const [left, bottom, right, top] = boxOfShape(long)
  assert.deepEqual([left, right, top, bottom < 2000 - 20], [1000, 1032, 2000, true])
})

test('the frame has only the part of a circle that the door takes', () => {
  assert.deepEqual(round(boxOfShape(door)), [0, 0, 900, 900])
  const far: Shape = { type: 'line', from: [0, 0], to: [5000, 0] }
  const all = [{ n: 1, layer: '0', shape: door }, { n: 2, layer: '0', shape: line }, { n: 3, layer: '0', shape: far, isRefused: true as const }]
  assert.deepEqual(round(boxOfSteps(all)!), [0, 0, 900, 900])
  assert.equal(boxOfSteps(all.slice(2)), null)
})

test('a batch that comes at once is drawn one after the other over a few seconds', () => {
  for (const waiting of [100, 300, 2000]) {
    let pen: Progress = { count: 0, share: 0, time: stepTime(waiting) }
    let ms = 0
    for (; pen.count < waiting / 2; ms += 16) pen = forward(pen, 16, waiting)
    assert.ok(ms > 1500 && ms < 2100, `half of ${waiting}: ${ms}`)
  }
})

test('however many steps wait, the page is done with them in under four seconds', () => {
  for (const waiting of [1, 4, 50, 500, 2000]) {
    let pen: Progress = { count: 0, share: 0, time: stepTime(waiting) }
    let ms = 0
    for (; pen.count < waiting; ms += 16) pen = forward(pen, 16, waiting)
    assert.ok(ms <= 3700, `${waiting}: ${ms}`)
  }
})

test('the frame goes around all of a text, wherever its point is and however it is turned', () => {
  const text = (more: object) => round(boxOfShape({ type: 'text', at: [100, 100], height: 10, value: 'x'.repeat(100), rotation_deg: 0, ...more } as Shape))
  assert.deepEqual(text({}), [100, 100, 900, 110])
  assert.deepEqual(text({ justify: 'MC' }), [-300, 95, 500, 105])
  assert.deepEqual(text({ rotation_deg: 90 }), [90, 100, 100, 900])
  assert.deepEqual(text({ value: '房间' }), [100, 100, 120, 110])
})
