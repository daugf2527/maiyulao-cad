import assert from 'node:assert/strict'
import { test } from 'node:test'
import { clean } from './typed.ts'

test('takes out only what the CLI refuses', () => {
  assert.deepEqual(clean('钢 {S275}\\', {}), { text: '钢 {S275}\\', caret: 9, refused: null })
  assert.deepEqual(clean('a\tb\u0001c\nd', {}), { text: 'a b c d', caret: 7, refused: null })
  assert.deepEqual(clean('a\tb\nc', { long: true }), { text: 'a b\nc', caret: 5, refused: null })
})

test('says when a text is too long, and never cuts an emoji in half', () => {
  assert.deepEqual(clean('x'.repeat(255), {}), { text: 'x'.repeat(255), caret: 255, refused: null })
  assert.deepEqual(clean('x'.repeat(256), {}), { text: 'x'.repeat(255), caret: 255, refused: 'line' })
  assert.equal(clean(`${'x'.repeat(254)}😀`, {}).text, 'x'.repeat(254))
  assert.deepEqual(clean('x'.repeat(16_385), { long: true }), { text: 'x'.repeat(16_384), caret: 16_384, refused: 'long' })
  // Only what is new is cut.
  assert.deepEqual(clean(`ab123${'x'.repeat(252)}`, {}, 5), { text: `ab1${'x'.repeat(252)}`, caret: 3, refused: 'line' })
})
