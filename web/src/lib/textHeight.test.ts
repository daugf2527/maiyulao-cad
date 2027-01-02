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

test('the size of the drawing is what plots, so a smaller sheet gets smaller text', () => {
  // architectural_example-imperial.dwg in Model: 480 x 615 once its dimensional constraints no longer frame it (#1329),
  // 1096 x 771 before. Its style for paper is an eighth of an inch, far too small for either.
  assert.equal(usualHeight([], Math.hypot(480.01, 615.01), 0.125), 8)
  assert.equal(usualHeight([], Math.hypot(1096, 771), 0.125), 10)
  // The round number has one digit, on both sides of a power of ten.
  assert.equal(usualHeight([], 949), 9)
  assert.equal(usualHeight([], 950), 10)
})
