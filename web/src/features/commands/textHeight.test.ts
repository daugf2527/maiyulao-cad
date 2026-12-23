import assert from 'node:assert/strict'
import { test } from 'node:test'
import { usualHeight } from './textHeight.ts'

test('text gets the height that most text in the drawing has', () => {
  assert.equal(usualHeight([{ height: 3 }, { height: 800 }, { height: 3 }, { height: 0 }], 5000), 3)
  assert.equal(usualHeight([], 5321), 50)
  assert.equal(usualHeight([], 0), 1)
})
