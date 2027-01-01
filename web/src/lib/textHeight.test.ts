import assert from 'node:assert/strict'
import { test } from 'node:test'
import { usualHeight } from '../../shared/textHeight.ts'

test('text gets the height that most text in the drawing has', () => {
  assert.equal(usualHeight([{ height: 3 }, { height: 800 }, { height: 3 }, { height: 0 }], 5000), 3)
  assert.equal(usualHeight([], 5321), 50)
  assert.equal(usualHeight([], 0), 1)
})

test('without other text it is as high as the text of dimensions, unless that is only for paper', () => {
  // The first line of a new drawing is short, and the text must not be as small as that.
  assert.equal(usualHeight([], 900, 250, true), 250)
  assert.equal(usualHeight([], 23_000, 250), 250)
  assert.equal(usualHeight([], 23_000, 2.5), 200)
  // A plan in metres with a style for paper: 2.5 would be as high as a door.
  assert.equal(usualHeight([], 30, 2.5), 0.3)
  assert.equal(usualHeight([{ height: 300 }], 900, 250), 300)
})
