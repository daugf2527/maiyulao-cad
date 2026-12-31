import assert from 'node:assert/strict'
import { test } from 'node:test'
import { textHeightIn } from './textHeight.ts'

const styles = (dimStyle: string) => ({ dimStyles: [{ name: 'Standard', height: 3.5, decimals: 2, comma: false }], dimStyle })
const box = { bbox: { width: 300, height: 400 } }

test('a drawing without text gets the height of the style it uses, in whatever case it names it', () => {
  assert.equal(textHeightIn(box, false, styles('STANDARD')), 3.5)
  assert.equal(textHeightIn(box, false, styles('Standard')), 3.5)
  // Another name is not that style, and the height is a round one for the size of the drawing.
  assert.equal(textHeightIn(box, false, styles('Standard 2')), 5)
})
