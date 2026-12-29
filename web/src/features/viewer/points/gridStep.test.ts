import assert from 'node:assert/strict'
import { test } from 'node:test'
import { gridLimit, gridStep, gridTicks } from './gridStep.ts'

test('gridTicks covers the visible range with exact integer indices', () => {
  assert.deepEqual(gridTicks(570_000, 570_100, 20, 6), [28500, 28501, 28502, 28503, 28504, 28505])
})

test('gridTicks returns empty when float64 ULP far from origin cannot separate step', () => {
  const far = 2_812_832.9494
  assert.deepEqual(gridTicks(far, far + 1e-9, 1e-12, Number.MAX_SAFE_INTEGER), [])
  assert.deepEqual(gridTicks(0, 10, 0, 100), [])
  assert.deepEqual(gridTicks(10, 0, 1, 100), [])
})

test('gridTicks covers negative and zero-straddling ranges', () => {
  assert.deepEqual(gridTicks(-100, -41, 20, 10), [-5, -4, -3])
  assert.deepEqual(gridTicks(-50, 50, 20, 10), [-2, -1, 0, 1, 2])
  // Index 0 is +0, so `i * step` and `i % MAJOR` treat it as the origin line.
  assert.ok(Object.is(gridTicks(-10, 10, 20, 10)[0], 0))
  assert.deepEqual(gridTicks(-1e6 - 1, -1e6 + 1, 1, 10), [-1_000_001, -1_000_000, -999_999])
  assert.deepEqual(gridTicks(-0.5, -0.1, 1, 10), [])
})

test('gridTicks stops at the limit instead of building a grid too dense to display', () => {
  assert.deepEqual(gridTicks(0, 100, 20, 6), [0, 1, 2, 3, 4, 5])
  assert.deepEqual(gridTicks(0, 100, 20, 5), [])
  assert.deepEqual(gridTicks(0, 1e9, 1e-3, gridLimit(1920)), [])
  assert.deepEqual(gridTicks(0, 10, 1, 0), [])
  assert.deepEqual(gridTicks(0, 10, 1, Number.NaN), [])
})

test('gridLimit bounds every grid that gridStep picks for the screen', () => {
  assert.equal(gridLimit(1400), 101)
  assert.equal(gridLimit(1401), 102)
  assert.equal(gridLimit(0), 0)
  assert.equal(gridLimit(-5), 0)
  assert.equal(gridLimit(Number.NaN), 0)
  for (const pixels of [1, 13, 14, 15, 799, 1400, 1920, 3841]) {
    for (const worldPerPixel of [1e-9, 0.0173, 0.5, 1, 3.7, 250, 1e7]) {
      for (const origin of [0, -2_812_832.9494, 570_000.123, -1e9]) {
        const step = gridStep(worldPerPixel)
        const ticks = gridTicks(origin, origin + pixels * worldPerPixel, step, gridLimit(pixels))
        const all = gridTicks(origin, origin + pixels * worldPerPixel, step, Number.MAX_SAFE_INTEGER)
        assert.deepEqual(ticks, all, `${pixels}px at ${worldPerPixel} from ${origin}`)
      }
    }
  }
})
