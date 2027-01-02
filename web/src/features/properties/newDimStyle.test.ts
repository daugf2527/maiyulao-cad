import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { DimStyle } from '../../../shared/types.ts'
import { newDimStyle, STANDARD } from './newDimStyle.ts'

const style = (name: string, height: number): DimStyle => ({ name, height, decimals: 2, comma: false })
const plan = style('Plan 100', 250)
const standard = style('Standard', 2.5)
const table = [plan, standard]

test('the style the drawing uses is found in any case, like the server finds it', () => {
  // $DIMSTYLE says STANDARD, the table says Standard: not the first style, and not the built-in 0.18.
  assert.equal(newDimStyle(table, null, 'STANDARD'), standard)
  assert.equal(newDimStyle(table, undefined, 'standard'), standard)
  assert.equal(newDimStyle(table, null, 'Standard'), standard)
})

test('a chosen style wins, also in another case, and keeps the drawing\'s own name', () => {
  assert.equal(newDimStyle(table, 'plan 100', 'STANDARD'), plan)
  assert.equal(newDimStyle(table, 'PLAN 100', 'STANDARD').name, 'Plan 100')
  // A choice that is no longer there falls back to the style in use.
  assert.equal(newDimStyle(table, 'Gone', 'STANDARD'), standard)
  assert.equal(newDimStyle(table, '', 'standard'), standard)
})

test('without a match it is the first style, or the built-in one before the drawing was read', () => {
  assert.equal(newDimStyle(table, null, 'Plan100'), plan)
  assert.equal(newDimStyle(table, null, undefined), plan)
  assert.equal(newDimStyle([], null, 'STANDARD'), STANDARD)
  // Case folding never turns a letter outside ASCII into an ASCII one (acadrust normalize_name).
  assert.equal(newDimStyle([style('YAZI', 1), style('Yazı', 3)], null, 'yazı').height, 3)
})
