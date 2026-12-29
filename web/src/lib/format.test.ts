import assert from 'node:assert/strict'
import { test } from 'node:test'
import { en } from '../i18n/en.ts'
import { zhCN } from '../i18n/zh-CN.ts'
import { count, dimensionDifference, fileSize, formatFor, size } from './format.ts'

test('nullable and non-finite metrics render em-dash instead of throwing', () => {
  const mm = { name: 'Millimeters', to_meters: 0.001 }
  assert.equal(formatFor(en).area(null, mm), '—')
  assert.equal(formatFor(zhCN).area(null), '—')
  assert.equal(formatFor(en).length(null, mm), '—')
  assert.equal(formatFor(en).area(Number.NaN, mm), '—')
  assert.equal(formatFor(en).length(Number.POSITIVE_INFINITY), '—')
  assert.equal(count(null), '—')
  assert.equal(size(null, 'mm'), '—')
  assert.equal(fileSize(null), '—')
})

test('dimensionDifference treats null parsed_shown as hand-edited', () => {
  assert.equal(dimensionDifference({ parsed_shown: null, measured_cad: 120 }, 'mm', en.check), en.check.byHand)
  assert.equal(dimensionDifference({ parsed_shown: undefined, measured_cad: 120 }, 'mm', en.check), en.check.byHand)
  assert.equal(dimensionDifference({ parsed_shown: 125, measured_cad: 120 }, 'mm', en.check), '5 mm too long')
  assert.equal(dimensionDifference({ parsed_shown: 118, measured_cad: 120 }, 'mm', en.check), '2 mm too short')
})

test('size keeps every digit the value has in any unit, and adds none', () => {
  // A metre drawing: half a millimetre and less used to read as "0 m".
  assert.equal(size(0.0004, 'm'), '0.0004 m')
  assert.equal(size(4e-7, 'm'), '0.0000004 m')
  assert.equal(size(2812832.9494, 'm'), '2812832.9494 m')
  // A millimetre drawing keeps its whole numbers plain, as written on the sheet.
  assert.equal(size(1200, 'mm'), '1200 mm')
  assert.equal(size(1234.5678, 'mm'), '1234.5678 mm')
  assert.equal(size(0, 'mm'), '0 mm')
  assert.equal(size(Number.NaN, 'mm'), '—')
  assert.equal(size(Number.NEGATIVE_INFINITY, 'mm'), '—')
})

test('dimensionDifference shows sub-unit gaps exactly and without float64 noise', () => {
  assert.equal(dimensionDifference({ parsed_shown: 2.5, measured_cad: 2.4996 }, 'm', en.check), '0.0004 m too long')
  assert.equal(dimensionDifference({ parsed_shown: 2812832.9494, measured_cad: 2812832.95 }, 'm', en.check), '0.0006 m too short')
  // 8000 - 7999.99 is 0.010000000000218279 in float64.
  assert.equal(dimensionDifference({ parsed_shown: 8000, measured_cad: 7999.99 }, 'mm', en.check), '0.01 mm too long')
  assert.equal(dimensionDifference({ parsed_shown: 0.1, measured_cad: 0.3 }, 'm', en.check), '0.2 m too short')
})

test('dimensionDifference says the sizes agree instead of "0 … too short"', () => {
  assert.equal(dimensionDifference({ parsed_shown: 120, measured_cad: 120 }, 'mm', en.check), en.check.same)
  assert.equal(dimensionDifference({ parsed_shown: 0.3, measured_cad: 0.3 }, 'm', zhCN.check), zhCN.check.same)
  assert.equal(dimensionDifference({ parsed_shown: 0, measured_cad: 0 }, 'mm', en.check), en.check.same)
  // The smallest real gap is still a gap.
  assert.equal(dimensionDifference({ parsed_shown: 120.001, measured_cad: 120 }, 'mm', en.check), '0.001 mm too long')
  assert.notEqual(dimensionDifference({ parsed_shown: 120, measured_cad: 120.01 }, 'mm', en.check), en.check.same)
  assert.equal(dimensionDifference({ parsed_shown: Number.POSITIVE_INFINITY, measured_cad: 120 }, 'mm', en.check), en.check.byHand)
  assert.equal(dimensionDifference({ parsed_shown: 120, measured_cad: Number.NaN }, 'mm', en.check), en.check.byHand)
})
