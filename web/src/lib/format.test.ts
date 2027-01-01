import assert from 'node:assert/strict'
import { test } from 'node:test'
import { en } from '../i18n/en.ts'
import { zhCN } from '../i18n/zh-CN.ts'
import { count, countAtLeast, dimensionDifference, fileSize, formatFor, size } from './format.ts'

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

test('countAtLeast marks only a positive lower bound', () => {
  assert.equal(countAtLeast(1234, true), '≥ 1,234')
  assert.equal(countAtLeast(1234, false), '1,234')
  assert.equal(countAtLeast(0, true), '0')
  assert.equal(countAtLeast(-0, true), count(-0))
  assert.equal(countAtLeast(undefined, true), count(undefined))
  assert.equal(countAtLeast(Number.NaN, true), count(Number.NaN))
})
