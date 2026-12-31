import assert from 'node:assert/strict'
import { test } from 'node:test'
import { placedObjects } from './objects.ts'

test('a deferred opening does not show its top-level count as the number of objects', () => {
  assert.equal(placedObjects({ visible_entities: 1, expansion_deferred: true }), undefined)
})

test('an expanded opening and the detail answer show their placed count', () => {
  assert.equal(placedObjects({ visible_entities: 12, expansion_deferred: false }), 12)
  // The detail answer carries no expansion flag: its count is always the placed one.
  assert.equal(placedObjects({ visible_entities: 12 }), 12)
  assert.equal(placedObjects({ visible_entities: 0, expansion_deferred: false }), 0)
})
