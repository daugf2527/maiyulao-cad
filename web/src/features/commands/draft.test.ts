import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Shape } from '../../../shared/types.ts'
import type { DrawTool } from '../../lib/types.ts'
import { addNumber, addPoint, choose, isDone, offerFor, optionsOf, promptFor, shapesOf, startDraft, type Draft } from './draft.ts'
import { optionFor } from './options.ts'

/** Answers a command: a point, a number, or the letters of an option. */
function draw(tool: DrawTool, ...answers: ([number, number] | number | string)[]): Draft {
  return answers.reduce<Draft>((draft, answer) => {
    const next =
      typeof answer === 'string' ? choose(draft, optionFor(optionsOf(draft), answer)!)
      : typeof answer === 'number' ? addNumber(draft, answer)
      : addPoint(draft, { x: answer[0], y: answer[1] })
    assert.ok(next, `${tool}: ${String(answer)}`)
    return next
  }, startDraft(tool))
}
const only = (draft: Draft): Shape => {
  assert.equal(shapesOf(draft).length, 1)
  return shapesOf(draft)[0]!
}
const close = (a: number, b: number) => assert.ok(Math.abs(a - b) < 1e-9, `${a} is not ${b}`)

test('LINE makes one line for each part, and Close goes back to the start', () => {
  const open = draw('line', [0, 0], [10, 0], [10, 5])
  assert.equal(shapesOf(open).length, 2)
  assert.equal(isDone(open), false)
  const closed = choose(open, 'close')!
  assert.equal(isDone(closed), true)
  assert.deepEqual(shapesOf(closed)[2], { type: 'line', from: [10, 5], to: [0, 0] })
  assert.equal(shapesOf(choose(open, 'undo')!).length, 1)
  assert.equal(addPoint(open, { x: 10, y: 5 }), null)
})

test('PLINE is one object, and an arc leaves in the direction the line had', () => {
  const line = only(draw('polyline', [0, 0], [10, 0], 'A', [10, 10]))
  assert.ok(line.type === 'polyline' && !line.closed)
  assert.equal(line.bulges.length, 3)
  // A half circle to the left.
  close(line.bulges[1]!, 1)
  assert.equal(line.bulges[2], 0)
  const back = only(draw('polyline', [0, 0], [10, 0], 'A', [10, 10], 'L', [0, 10], 'C'))
  assert.ok(back.type === 'polyline' && back.closed && back.bulges.length === 4)
  close(back.bulges[1]!, 1)
  assert.equal(only(draw('polyline', [0, 0], [10, 0], 'A', [10, 10], 'U')).type, 'polyline')
  // An arc cannot leave straight back.
  assert.equal(addPoint(draw('polyline', [0, 0], [10, 0], 'A'), { x: 5, y: 0 }), null)
})

test('RECTANG needs two sides', () => {
  const start = draw('rectangle', [5, 5])
  assert.equal(addPoint(start, { x: 5, y: 9 }), null)
  const box = addPoint(start, { x: 0, y: 0 })!
  assert.ok(isDone(box))
  assert.deepEqual(only(box), { type: 'polyline', points: [[5, 5], [0, 5], [0, 0], [5, 0]], bulges: [0, 0, 0, 0], closed: true })
})

test('CIRCLE by radius, diameter, two points and three points', () => {
  assert.deepEqual(only(draw('circle', [1, 2], 5)), { type: 'circle', center: [1, 2], radius: 5 })
  assert.deepEqual(only(draw('circle', [1, 2], 'D', 5)), { type: 'circle', center: [1, 2], radius: 2.5 })
  assert.deepEqual(only(draw('circle', '2P', [0, 0], [10, 0])), { type: 'circle', center: [5, 0], radius: 5 })
  assert.deepEqual(only(draw('circle', '3P', [0, 0], [10, 0], [5, 5])), { type: 'circle', center: [5, 0], radius: 5 })
  assert.equal(addPoint(draw('circle', '3P', [0, 0], [10, 0]), { x: 20, y: 0 }), null)
  assert.equal(addNumber(draw('circle', [1, 2]), 0), null)
  assert.equal(offerFor(draw('circle', [1, 2]), { height: 3, radius: 7 }), 7)
  assert.equal(offerFor(draw('circle', [1, 2], 'D'), { height: 3, radius: 7 }), 14)
  assert.equal(offerFor(draw('circle', [1, 2]), { height: 3, radius: null }), null)
})

test('ARC goes through its three points, whichever way round', () => {
  for (const [start, end] of [[[10, 0], [-10, 0]], [[-10, 0], [10, 0]]] as [number, number][][]) {
    const arc = only(draw('arc', start!, [0, 10], end!))
    assert.ok(arc.type === 'arc')
    close(arc.start_deg, 0)
    close(arc.end_deg, 180)
    close(arc.radius, 10)
  }
  const expected = { type: 'arc', center: [0, 0], radius: 10, start_deg: 0, end_deg: 90 }
  assert.deepEqual(only(draw('arc', 'C', [0, 0], [10, 0], [0, 3])), expected)
  assert.deepEqual(only(draw('arc', [10, 0], 'C', [0, 0], [0, 3])), expected)
  // A typed angle counts from the start, and less than 0 goes with the clock.
  for (const typed of [draw('arc', 'C', [0, 0], [10, 0], 90), draw('arc', 'C', [0, 0], [0, 10], -90), draw('arc', [0, 10], 'C', [0, 0], -90)]) {
    const arc = only(typed)
    assert.ok(arc.type === 'arc')
    close(arc.start_deg, 0)
    close(arc.end_deg, 90)
  }
  assert.equal(addNumber(draw('arc', 'C', [0, 0], [10, 0]), 360), null)
})

test('TEXT asks for a place, a height and an angle, and puts lines below each other', () => {
  let text = draw('text', [0, 0])
  assert.equal(promptFor(text), 'textHeight')
  const sizes = { height: 3, radius: 7 }
  assert.equal(offerFor(draw('text'), sizes), null)
  text = addNumber(text, offerFor(text, sizes)!)!
  assert.equal(promptFor(text), 'textAngle')
  text = addNumber(text, offerFor(text, sizes)!)!
  assert.equal(promptFor(text), 'textLine')
  assert.equal(offerFor(text, sizes), null)
  const [first, second] = shapesOf({ ...text, lines: ['one', '', 'three'] })
  assert.deepEqual(first, { type: 'text', at: [0, 0], value: 'one', height: 3, rotation_deg: 0 })
  assert.ok(second?.type === 'text' && second.value === 'three')
  close(second.at[1], -10)
  const upright = draw('text', [0, 0], 3, 90)
  const [, right] = shapesOf({ ...upright, lines: ['a', 'b'] })
  assert.ok(right?.type === 'text')
  close(right.at[0], 5)
})

test('options are only offered when they work', () => {
  assert.deepEqual(optionsOf(draw('line', [0, 0], [1, 0])), ['undo'])
  assert.deepEqual(optionsOf(draw('polyline', [0, 0], [1, 0], [1, 1])), ['arc', 'close', 'undo'])
  assert.deepEqual(optionsOf(startDraft('circle')), ['threePoint', 'twoPoint'])
  assert.equal(optionFor(optionsOf(startDraft('line')), 'C'), undefined)
})

test('TEXT sits around its point as chosen', () => {
  const start = startDraft('text')
  assert.equal(promptFor(start), 'textAt')
  const asking = choose(start, optionFor(optionsOf(start), 'J')!)!
  assert.equal(promptFor(asking), 'textJustify')
  const chosen = choose(asking, optionFor(optionsOf(asking), 'MC')!)!
  assert.equal(promptFor(chosen), 'textPoint')
  const written = { ...draw('text', 'J', 'TR', [5, 5], 2, 0), lines: ['one', 'two'] }
  assert.deepEqual(shapesOf(written).map((shape) => shape.type === 'text' && shape.justify), ['TR', 'TR'])
  // Left is what a text does by itself, so it is not said.
  assert.ok(!('justify' in shapesOf({ ...draw('text', [5, 5], 2, 0), lines: ['one'] })[0]!))
})
