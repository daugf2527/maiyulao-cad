import assert from 'node:assert/strict'
import { test } from 'node:test'
import { blankBox, inInches } from '../../shared/blankSheet.ts'

test('an empty sheet is about as big as a floor of a house, in the unit of the drawing', () => {
  assert.deepEqual(blankBox({ name: 'Millimeters', to_meters: 0.001 }), [0, 0, 20_000, 12_000])
  assert.deepEqual(blankBox({ name: 'Meters', to_meters: 1 }), [0, 0, 20, 12])
  assert.deepEqual(blankBox({ name: 'Inches', to_meters: 0.0254 }), [0, 0, 720, 480])
  assert.deepEqual(blankBox({ name: 'Feet', to_meters: 0.3048 }), [0, 0, 60, 40])
  assert.deepEqual(blankBox({ name: 'Unitless', to_meters: null }), [0, 0, 20_000, 12_000])
  assert.deepEqual(blankBox(), [0, 0, 20_000, 12_000])
})

test('inches are known by the name that the CLI gives them', () => {
  assert.deepEqual(['Inches', 'inches', 'Feet', 'Millimeters'].map((name) => inInches({ name, to_meters: 1 })), [true, true, true, false])
  assert.equal(inInches(), false)
})
