import assert from 'node:assert/strict'
import { test } from 'node:test'
import { tileScale } from './tiles.ts'

test('tiles have their usual size in every unit and with both pattern libraries', () => {
  const [mm, metres, inches] = [{ name: 'Millimeters', to_meters: 0.001 }, { name: 'Meters', to_meters: 1 }, { name: 'Inches', to_meters: 0.0254 }]
  assert.deepEqual([tileScale(mm, false), tileScale(metres, false), tileScale(inches, true)], [94.49, 0.09449, 96])
  assert.equal(tileScale(mm, true), 2400, 'a drawing in millimeters with the patterns of inches')
  assert.deepEqual([tileScale(mm, undefined), tileScale(inches, undefined)], [94.49, 96])
  assert.equal(tileScale({ name: 'Unitless', to_meters: null }, false), undefined)
})
