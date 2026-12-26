import assert from 'node:assert/strict'
import { test } from 'node:test'
import { wrap } from './wrap.ts'

test('breaks between words and between Chinese characters, and keeps empty lines', () => {
  assert.deepEqual(wrap('one two three', 10, 50), ['one two', 'three'])
  assert.deepEqual(wrap('一二三四五', 10, 30), ['一二三', '四五'])
  assert.deepEqual(wrap('a\n\nb', 10, 50), ['a', '', 'b'])
  assert.deepEqual(wrap('one two three', 10, 0), ['one two three'])
  // A word that is wider than the box stays whole.
  assert.deepEqual(wrap('unbreakable x', 10, 20), ['unbreakable', 'x'])
  assert.deepEqual(wrap('', 10, 20), [''])
})
