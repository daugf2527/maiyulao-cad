import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Entity, Part, Vec } from '../../../../shared/types.ts'
import { select, selectionOf } from './focus.ts'
import { isInside, touches } from './hitTest.ts'

const NONE = new Set<string>()
const part = (points: Vec[], etype = 'LWPOLYLINE', closed = true, layer = '0'): Part => ({ etype, layer, bbox: [0, 0, 10, 10], closed, points })
const object = (...parts: Part[]): Entity => ({
  handle_hex: '1', etype: 'LINE', layer: '0', bbox: [0, 0, 10, 10], text: null, length: 40, area: 0, parts,
})

test('a crossing box takes lines it touches, not lines that only surround it', () => {
  const square = object(part([[0, 0], [10, 0], [10, 10], [0, 10]]))
  assert.equal(touches([4, 4, 6, 6], square, NONE), false)
  assert.equal(touches([9, 4, 12, 6], square, NONE), true)
  assert.equal(touches([-1, 4, 1, 6], square, NONE), true, 'the closing side counts')
  const line = object(part([[0, 0], [10, 10]], 'LINE', false))
  assert.equal(touches([4, 5, 6, 7], line, NONE), true)
  assert.equal(touches([8, 0, 10, 2], line, NONE), false)
  assert.equal(touches([4, 4, 6, 6], object(part([[0, 0], [10, 10]], 'MTEXT')), NONE), true, 'text is picked by its area')
})

test('hidden pieces cannot be picked, and do not have to fit in the box', () => {
  const door = object(part([[0, 0], [10, 0]], 'LINE', false, 'DOOR'), { ...part([], 'TEXT', false, 'TAG'), bbox: [20, 0, 30, 5] })
  assert.equal(isInside([-1, -1, 11, 11], door, NONE), false)
  assert.equal(isInside([-1, -1, 11, 11], door, new Set(['TAG'])), true)
  assert.equal(touches([19, 0, 22, 2], door, new Set(['TAG'])), false)
  assert.equal(isInside([-99, -99, 99, 99], door, new Set(['TAG', 'DOOR'])), false)
})

test('picking adds, and Shift takes away', () => {
  const [a, b] = ['A', 'B'].map((handle_hex) => ({ ...object(), handle_hex })) as [Entity, Entity]
  const units = { name: 'mm', to_meters: 0.001 }
  const both = select(select(null, [a], units, 'add'), [b, a], units, 'add')
  assert.deepEqual(selectionOf(both).map((e) => e.handle_hex), ['A', 'B'], 'the first one keeps its place')
  assert.deepEqual(selectionOf(select(both, [a], units, 'remove')).map((e) => e.handle_hex), ['B'])
  assert.equal(select(both, [a, b], units, 'remove'), null)
})

test('a finger adds with one tap and takes away with the next', () => {
  const [a, b] = ['A', 'B'].map((handle_hex) => ({ ...object(), handle_hex })) as [Entity, Entity]
  const units = { name: 'mm', to_meters: 0.001 }
  const both = select(select(null, [a], units, 'toggle'), [b], units, 'toggle')
  assert.deepEqual(selectionOf(both).map((e) => e.handle_hex), ['A', 'B'])
  assert.deepEqual(selectionOf(select(both, [a], units, 'toggle')).map((e) => e.handle_hex), ['B'])
})

test('same handle in different PaperSpace viewports stays distinct in selection', () => {
  const vp2 = { ...object(), handle_hex: '2DA', space: 'Layout1:VP2' }
  const vp3 = { ...object(), handle_hex: '2DA', space: 'Layout1:VP3' }
  const units = { name: 'mm', to_meters: 0.001 }
  const both = select(select(null, [vp2], units, 'add'), [vp3], units, 'add')
  assert.equal(selectionOf(both).length, 2)
  assert.deepEqual(selectionOf(select(both, [vp2], units, 'remove')).map((e) => e.space), ['Layout1:VP3'])
})
