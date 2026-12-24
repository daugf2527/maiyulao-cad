import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Entity } from '../../../shared/types.ts'
import { differs, lookOf, settingsOf, shared } from './look.ts'

const line = { handle_hex: '1F', etype: 'LINE', layer: 'Walls', bbox: [0, 0, 1, 1] } as Entity
const byLayer = { layer: 'Walls', color: 256, lineType: 'ByLayer', weight: -1 }

test('what an object does not have of its own comes from its layer', () => {
  assert.deepEqual(lookOf(line, {}), byLayer)
  assert.deepEqual(lookOf(line, { '1F': { color: 1, weight: 50 } }), { ...byLayer, color: 1, weight: 50 })
})

test('nothing is guessed before the drawing was read', () => {
  assert.deepEqual(lookOf(line, null), { layer: 'Walls', color: null, lineType: null, weight: null })
  assert.equal(lookOf(line, null, { color: 3 }).color, 3)
})

test('the newest change wins, and an older change of something else stays', () => {
  const set = settingsOf([
    { handles: ['1F', '20'], settings: { color: 1, layer: 'Doors' } },
    { handles: ['1F'], settings: { color: 5 } },
  ])
  assert.deepEqual(lookOf(line, { '1F': { color: 2 } }, set.get('1F')), { ...byLayer, layer: 'Doors', color: 5 })
  assert.deepEqual(set.get('20'), { color: 1, layer: 'Doors' })
})

test('objects share a value only when all of them have it', () => {
  const looks = [byLayer, { ...byLayer, color: 1 }]
  assert.deepEqual([shared(looks, 'layer'), shared(looks, 'color'), shared([], 'layer')], ['Walls', undefined, undefined])
})

test('an object that already has the value is left out of the change', () => {
  assert.equal(differs(byLayer, { layer: 'Walls' }), false)
  // The names of line types may be written in capitals or not.
  assert.equal(differs(byLayer, { linetype: 'BYLAYER' }), false)
  assert.equal(differs(byLayer, { layer: 'Walls', color: 1 }), true)
  assert.equal(differs({ ...byLayer, weight: null }, { lineweight: 25 }), true)
})

test('each text of a block changes on its own', () => {
  const set = settingsOf([
    { handles: ['A'], settings: { attributes: { DATE: '1 May', SCALE: '1:50' } } },
    { handles: ['A'], settings: { attributes: { DATE: '2 May' } } },
    { handles: ['A'], settings: { color: 1 } },
  ])
  assert.deepEqual(set.get('A'), { attributes: { DATE: '2 May', SCALE: '1:50' }, color: 1 })
})
