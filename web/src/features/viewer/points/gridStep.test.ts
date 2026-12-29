import assert from 'node:assert/strict'
import { test } from 'node:test'
import { gridTicks } from './gridStep.ts'

test('gridTicks covers the visible range with exact integer indices', () => {
  assert.deepEqual(gridTicks(570_000, 570_100, 20), [28500, 28501, 28502, 28503, 28504, 28505])
})

test('gridTicks returns empty when float64 ULP far from origin cannot separate step', () => {
  const far = 2_812_832.9494
  assert.deepEqual(gridTicks(far, far + 1e-9, 1e-12), [])
  assert.deepEqual(gridTicks(0, 10, 0), [])
  assert.deepEqual(gridTicks(10, 0, 1), [])
})
